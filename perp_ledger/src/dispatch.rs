//! Perp outbox dispatcher: the sole engine writer for perp intents.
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
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use futures::Future;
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
use crate::client::PerpLedgerClient;
use crate::dispatch_status::DispatchSnapshot;
use crate::dispatch_status::SharedDispatchSnapshot;
use crate::types::InstrumentId;
use crate::types::OrderIntent;
use crate::types::OrderState;
use crate::types::OrderView;
use crate::types::OutboxKind;
use crate::types::OutboxRecord;
use crate::types::TargetId;

const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const WORKER_LOG_INTERVAL: Duration = Duration::from_secs(30);
const WORKER_RECONNECT_BACKOFF_MAX: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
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

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DispatchStats {
    pub scanned: u64,
    pub submitted: u64,
    pub cancelled: u64,
    /// All engine-rejected intents (expected crossings plus unexpected).
    pub rejected: u64,
    /// Rejections other than the known expected crossing reasons.
    pub rejected_unexpected: u64,
    /// Expected amend `AmendWouldCross` rejections (logged at INFO).
    pub rejected_amend_would_cross: u64,
    /// Expected post-only `PostOnlyWouldCross` rejections (logged at INFO).
    pub rejected_post_only_would_cross: u64,
    pub amended: u64,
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

struct Prepared {
    record: OutboxRecord,
    intent: OrderIntent,
    target: TargetId,
    request: MatchEngineRequest,
}

pub struct PerpDispatcher {
    ledger: PerpLedgerClient,
    targets: HashMap<TargetId, TargetClient>,
    page_limit: usize,
    idle: Duration,
    /// Idle watch for a claimable page. Zero keeps the fixed `idle` poll and
    /// commits a replicated claim every tick.
    await_pending: Duration,
    worker: u64,
    lease_ms: u64,
    /// Owner cell recorded on every bind. One-cell deployments use zero.
    cell: u32,
    claim_failures: FailureLog,
    claim_backoff: Backoff,
    prepare_failures: FailureLog,
    ledger_failures: FailureLog,
    /// Immutable instrument -> engine target mappings resolved on first use.
    instrument_targets: HashMap<InstrumentId, TargetId>,
    stats: DispatchStats,
    status_snapshot: SharedDispatchSnapshot,
}

impl PerpDispatcher {
    pub fn new(
        ledger: PerpLedgerClient,
        targets: HashMap<TargetId, EngineTarget>,
        page_limit: usize,
        idle: Duration,
    ) -> Result<Self, DispatchError> {
        let mut clients = HashMap::with_capacity(targets.len());
        for (target, config) in targets {
            clients.insert(target, TargetClient::new(config)?);
        }
        let worker = default_worker_id();
        Ok(Self {
            ledger,
            targets: clients,
            page_limit: page_limit.clamp(1, 4096),
            idle,
            await_pending: Duration::from_millis(1_000),
            worker,
            lease_ms: DEFAULT_LEASE_MS,
            cell: 0,
            claim_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            claim_backoff: Backoff::new(
                idle.max(Duration::from_millis(25)),
                WORKER_RECONNECT_BACKOFF_MAX,
            ),
            prepare_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            ledger_failures: FailureLog::new(WORKER_LOG_INTERVAL),
            instrument_targets: HashMap::new(),
            stats: DispatchStats::default(),
            status_snapshot: Arc::new(Mutex::new(DispatchSnapshot {
                worker,
                cell: 0,
                stats: DispatchStats::default(),
            })),
        })
    }

    /// Sets the replicated lease owner and length. A claimant renews its own
    /// lease on every tick.
    pub fn with_lease(mut self, worker: u64, lease_ms: u64) -> Self {
        self.worker = worker.max(1);
        self.lease_ms = lease_ms.clamp(1_000, 300_000);
        self.publish_status();
        self
    }

    /// Enables the idle `AwaitPending` watch. Zero restores the fixed poll;
    /// the server caps a single wait at 5 s.
    pub fn with_await_pending(mut self, wait: Duration) -> Self {
        self.await_pending = wait.min(Duration::from_millis(5_000));
        self
    }

    pub fn await_pending(&self) -> Duration {
        self.await_pending
    }

    pub fn worker(&self) -> u64 {
        self.worker
    }

    /// Sets the replicated owner cell this dispatcher records on every bind.
    pub fn with_cell(mut self, cell: u32) -> Self {
        self.cell = cell;
        self.publish_status();
        self
    }

    pub fn stats(&self) -> DispatchStats {
        self.stats
    }

    /// Shared point-in-time snapshot served by `--status-addr`.
    pub fn status_snapshot(&self) -> SharedDispatchSnapshot {
        Arc::clone(&self.status_snapshot)
    }

    fn publish_status(&self) {
        let mut snapshot = self
            .status_snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *snapshot = DispatchSnapshot {
            worker: self.worker,
            cell: self.cell,
            stats: self.stats,
        };
    }

    pub async fn run_until(&mut self, shutdown: impl Future<Output = ()>) {
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                _ = &mut shutdown => break,
                _ = self.tick() => {}
            }
        }
        self.publish_status();
    }

    pub async fn tick(&mut self) {
        self.tick_once().await;
        self.publish_status();
    }

    async fn tick_once(&mut self) {
        let target_filter: Vec<TargetId> = self.targets.keys().copied().collect();
        let records = match self.claimable_page(&target_filter).await {
            Ok(records) => records,
            Err(ClientError::Status(status)) if status.code() == tonic::Code::Unimplemented => {
                // Older perp ledgers expose only the pending page. Keep the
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
                                "perp dispatcher could not read pending outbox; retrying with backoff"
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
                        "perp dispatcher could not claim outbox; retrying with backoff"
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
                "perp dispatcher outbox claim recovered"
            );
        }
        if records.is_empty() {
            // AwaitPending already waited the idle interval; do not add a
            // second blind sleep when the watch path is active.
            if self.await_pending.is_zero() {
                sleep(self.idle).await;
            }
            return;
        }
        self.stats.scanned += records.len() as u64;

        // Read the whole claimed page in one RPC instead of one GetOrder per
        // record, then resolve any unseen instrument mappings concurrently.
        let mut order_ids = Vec::new();
        let mut seen_orders = HashSet::new();
        for record in &records {
            if seen_orders.insert(record.order_id) {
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
                    "perp dispatcher batched order read returned an unexpected count"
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
                        "perp dispatcher could not read claimed orders; retrying with backoff"
                    );
                }
                sleep(self.claim_backoff.next_delay()).await;
                return;
            }
        };
        let views_by_order: HashMap<_, Option<OrderView>> =
            order_ids.into_iter().zip(views).collect();
        let missing_instruments: HashSet<InstrumentId> = views_by_order
            .values()
            .flatten()
            .map(|view| view.order.instrument)
            .filter(|instrument| !self.instrument_targets.contains_key(instrument))
            .collect();
        if !missing_instruments.is_empty() {
            let ledger = &self.ledger;
            let reads = missing_instruments.into_iter().map(move |instrument| {
                let ledger = ledger;
                async move { (instrument, ledger.instrument(instrument).await) }
            });
            for (instrument, result) in futures::future::join_all(reads).await {
                match result {
                    Ok(Some(spec)) => {
                        self.instrument_targets.insert(instrument, spec.target);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        self.stats.failures += 1;
                        if let Some(notice) = self.prepare_failures.fail() {
                            warn!(
                                %error,
                                instrument,
                                attempts = notice.attempts,
                                elapsed_ms = notice.elapsed_ms,
                                suppressed = notice.suppressed,
                                "perp dispatcher could not read an instrument"
                            );
                        }
                    }
                }
            }
        }

        // Prepare each record once, then group by engine target. One engine
        // batch can only address one target, so the page is coalesced per
        // target and each chunk is capped at the engine's 128-request limit.
        let mut groups: HashMap<TargetId, Vec<Prepared>> = HashMap::new();
        for record in records {
            let view = views_by_order.get(&record.order_id).cloned().flatten();
            match self.prepare(record, view) {
                Ok(Some(prepared)) => {
                    if let Some(recovered) = self.prepare_failures.succeed() {
                        info!(
                            attempts = recovered.attempts,
                            elapsed_ms = recovered.elapsed_ms,
                            suppressed = recovered.suppressed,
                            "perp dispatcher record preparation recovered"
                        );
                    }
                    if self.targets.contains_key(&prepared.target) {
                        groups.entry(prepared.target).or_default().push(prepared);
                    }
                }
                Ok(None) => {
                    if let Some(recovered) = self.prepare_failures.succeed() {
                        info!(
                            attempts = recovered.attempts,
                            elapsed_ms = recovered.elapsed_ms,
                            suppressed = recovered.suppressed,
                            "perp dispatcher record preparation recovered"
                        );
                    }
                }
                Err(error) => {
                    self.stats.failures += 1;
                    if let Some(notice) = self.prepare_failures.fail() {
                        warn!(
                            %error,
                            attempts = notice.attempts,
                            elapsed_ms = notice.elapsed_ms,
                            suppressed = notice.suppressed,
                            "perp dispatcher could not prepare a record"
                        );
                    }
                }
            }
        }
        for (target, prepared) in groups {
            for chunk in prepared.chunks(MAX_ENGINE_BATCH) {
                self.dispatch_group(target, chunk).await;
            }
        }
    }

    /// Waits for a claimable page before committing the replicated lease.
    /// An idle dispatcher therefore performs local `AwaitPending` reads only;
    /// it writes `ClaimOutbox` only when the preview page is non-empty.
    async fn claimable_page(
        &mut self,
        targets: &[TargetId],
    ) -> Result<Vec<OutboxRecord>, ClientError> {
        if !self.await_pending.is_zero() {
            let wait_ms = self.await_pending.as_millis().min(5_000) as u64;
            self.stats.await_waits += 1;
            match self
                .ledger
                .await_pending(
                    self.worker,
                    unix_ms(),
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
                    warn!("perp ledger has no AwaitPending RPC; falling back to idle polling");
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
                unix_ms(),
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
            }
            OutboxKind::Amend => {
                if intent.state.is_terminal()
                    || intent.cancel_pending
                    || intent.pending_amend.is_none()
                {
                    return Ok(None);
                }
            }
        }
        let target = self
            .instrument_targets
            .get(&intent.instrument)
            .copied()
            .ok_or_else(|| {
                DispatchError::Config(format!(
                    "instrument {} is not configured",
                    intent.instrument
                ))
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

    async fn dispatch_group(&mut self, target: TargetId, prepared: &[Prepared]) {
        if prepared.is_empty() {
            return;
        }
        let Some(client) = self.targets.get_mut(&target) else {
            self.stats.failures += 1;
            warn!(target, "no engine configured for a prepared perp record");
            return;
        };
        let engine_id = client.engine_id();
        let requests: Vec<MatchEngineRequest> =
            prepared.iter().map(|item| item.request.clone()).collect();
        let response = if requests.len() == 1 {
            client.write(&requests[0]).await
        } else {
            self.stats.batches += 1;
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
                        "perp engine dispatch recovered"
                    );
                }
                result
            }
            Err(error) => {
                // The lease expires and another tick retries; deterministic
                // engine keys make a duplicate write safe.
                self.stats.failures += 1;
                if let Some(notice) = client.write_failures.fail() {
                    warn!(
                        target,
                        ?error,
                        attempts = notice.attempts,
                        elapsed_ms = notice.elapsed_ms,
                        suppressed = notice.suppressed,
                        "batched perp engine dispatch failed; retrying with backoff"
                    );
                }
                return;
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
                "perp engine batch returned an unexpected response count"
            );
            let mut commands = Vec::new();
            for item in prepared {
                let response = match client.write(&item.request).await {
                    Ok(result) => {
                        if let Some(recovered) = client.write_failures.succeed() {
                            info!(
                                target,
                                attempts = recovered.attempts,
                                elapsed_ms = recovered.elapsed_ms,
                                suppressed = recovered.suppressed,
                                "perp engine dispatch recovered"
                            );
                        }
                        result.response
                    }
                    Err(error) => {
                        self.stats.failures += 1;
                        if let Some(notice) = client.write_failures.fail() {
                            warn!(
                                target,
                                ?error,
                                attempts = notice.attempts,
                                elapsed_ms = notice.elapsed_ms,
                                suppressed = notice.suppressed,
                                "per-record perp engine dispatch failed"
                            );
                        }
                        continue;
                    }
                };
                let applied = apply_response(item, &response, engine_id, self.cell, &mut commands);
                self.stats.submitted += applied.submitted;
                self.stats.rejected += applied.rejected;
                self.stats.rejected_unexpected += applied.rejected_unexpected;
                self.stats.rejected_amend_would_cross += applied.rejected_amend_would_cross;
                self.stats.rejected_post_only_would_cross += applied.rejected_post_only_would_cross;
                self.stats.cancelled += applied.cancelled;
                self.stats.amended += applied.amended;
            }
            self.submit_commands(commands).await;
            return;
        }

        let mut commands = Vec::new();
        for (item, response) in prepared.iter().zip(responses) {
            let applied = apply_response(item, &response, engine_id, self.cell, &mut commands);
            self.stats.submitted += applied.submitted;
            self.stats.rejected += applied.rejected;
            self.stats.rejected_unexpected += applied.rejected_unexpected;
            self.stats.rejected_amend_would_cross += applied.rejected_amend_would_cross;
            self.stats.rejected_post_only_would_cross += applied.rejected_post_only_would_cross;
            self.stats.cancelled += applied.cancelled;
            self.stats.amended += applied.amended;
        }
        self.submit_commands(commands).await;
    }

    async fn submit_commands(&mut self, commands: Vec<crate::types::PerpCommand>) {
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
                                    "perp ledger dispatch command failed; retrying"
                                );
                            }
                        }
                    }
                }
            }
            _ => {
                let count = commands.len();
                let fallback = commands.clone();
                match self
                    .ledger
                    .submit(&crate::types::PerpCommand::Batch { commands })
                    .await
                {
                    Ok(response) if response.batch.len() == count => {
                        self.note_ledger_success();
                        for (command, item) in fallback.into_iter().zip(response.batch) {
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
                        warn!("perp ledger dispatch batch returned an unexpected response count");
                    }
                    Err(error) => {
                        self.stats.failures += 1;
                        if let Some(notice) = self.ledger_failures.fail() {
                            warn!(
                                %error,
                                attempts = notice.attempts,
                                elapsed_ms = notice.elapsed_ms,
                                suppressed = notice.suppressed,
                                "perp ledger dispatch batch failed; retrying individually"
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
                "perp ledger dispatch recovered"
            );
        }
    }
}

#[derive(Default)]
struct Applied {
    submitted: u64,
    rejected: u64,
    rejected_unexpected: u64,
    rejected_amend_would_cross: u64,
    rejected_post_only_would_cross: u64,
    cancelled: u64,
    amended: u64,
}

fn apply_response(
    item: &Prepared,
    response: &MatchEngineResponse,
    engine_id: u64,
    cell: u32,
    commands: &mut Vec<crate::types::PerpCommand>,
) -> Applied {
    let mut applied = Applied::default();
    match item.record.kind {
        OutboxKind::Submit => {
            if response.error.is_some() || place_rejected(response) {
                let reason = log_engine_rejection(&item.intent, response);
                count_rejection(&mut applied, reason);
                commands.push(crate::types::PerpCommand::RejectPerpOrder {
                    order_id: item.intent.id,
                });
                applied.rejected = 1;
            } else if let Some(sequence) = response.sequence {
                commands.push(crate::types::PerpCommand::BindPerpOrder {
                    order_id: item.intent.id,
                    engine_id,
                    engine_sequence: sequence,
                    cell,
                });
                if let Some(terminal) = terminal_without_fill(response, sequence) {
                    match terminal {
                        OrderState::Cancelled => {
                            commands.push(crate::types::PerpCommand::CancelPerpOrder {
                                order_id: item.intent.id,
                            });
                        }
                        OrderState::Expired => {
                            commands.push(crate::types::PerpCommand::ExpirePerpOrder {
                                order_id: item.intent.id,
                            });
                        }
                        _ => {}
                    }
                }
                applied.submitted = 1;
            } else {
                count_rejection(&mut applied, None);
                commands.push(crate::types::PerpCommand::RejectPerpOrder {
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
                commands.push(crate::types::PerpCommand::CancelPerpOrder {
                    order_id: item.intent.id,
                });
                applied.cancelled = 1;
            }
        }
        OutboxKind::Amend => {
            if response.error.is_some() || has_rejected(response) {
                let reason = log_engine_rejection(&item.intent, response);
                count_rejection(&mut applied, reason);
                commands.push(crate::types::PerpCommand::RejectAmend {
                    order_id: item.intent.id,
                });
                applied.rejected = 1;
            } else {
                // Do not confirm from the dispatcher: the ingestor confirms
                // the pending terms when the replicated Amended event arrives,
                // so a fill that precedes that event still applies old terms.
                // Close the engine-write outbox record now; otherwise the next
                // tick re-sends the amend with the newly bound sequence and a
                // different dedupe key, which the engine rejects as stale.
                commands.push(crate::types::PerpCommand::AckAmendDispatch {
                    order_id: item.intent.id,
                });
                if let Some(sequence) =
                    amended_sequence(response, item.intent.engine_sequence.unwrap_or(0))
                    && item.intent.engine_sequence != Some(sequence)
                {
                    commands.push(crate::types::PerpCommand::BindPerpOrder {
                        order_id: item.intent.id,
                        engine_id,
                        engine_sequence: sequence,
                        cell,
                    });
                }
                applied.amended = 1;
            }
        }
    }
    applied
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
                client_order_id: Some(format!("perp-intent:{}", intent.id)),
            })
        }
        OutboxKind::Cancel => {
            let mut order = intent.engine_order;
            order.owner_id = Some(intent.user);
            order.sequence = intent.engine_sequence.unwrap_or(0);
            // A cancel may supersede an amend whose engine write succeeded but
            // whose Amended event the ingestor has not confirmed yet. The
            // engine key carries the amended price even while the ledger keeps
            // the old terms pending for fills ordered before the amend.
            order.price = intent
                .pending_amend
                .map_or(intent.price, |pending| pending.new_price);
            Some(MatchEngineRequest::Cancel {
                order,
                client_request_id: Some(format!(
                    "perp-cancel:{}:{}",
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
                    "perp-amend:{}:{}:{}:{}",
                    intent.id,
                    intent.engine_sequence.unwrap_or(0),
                    pending.new_price,
                    pending.new_volume
                )),
            })
        }
    }
}

/// The identity the engine gave the order after an amendment. The amend
/// request consumes its own sequence; a same-price reduction keeps the resting
/// order's sequence, while a reprice re-inserts it under a new one.
fn amended_sequence(response: &MatchEngineResponse, old_sequence: u64) -> Option<u64> {
    let mut current = old_sequence;
    let mut found = false;
    for event in &response.events {
        if event.kind != MatchEventKind::Amended {
            continue;
        }
        if event.previous_sequence == Some(current) || event.order_sequence == current {
            current = event.order_sequence;
            found = true;
        }
    }
    found.then_some(current)
}

fn has_rejected(response: &MatchEngineResponse) -> bool {
    response
        .events
        .iter()
        .any(|event| event.kind == MatchEventKind::Rejected)
}

fn is_expected_crossing_rejection(reason: Option<RejectReason>) -> bool {
    matches!(
        reason,
        Some(RejectReason::AmendWouldCross | RejectReason::PostOnlyWouldCross)
    )
}

/// Surface the engine's rejection reason in the dispatcher log. The ledger
/// intent only records the terminal state, so the reason would otherwise be
/// lost to operators. Known crossing rejections from the liquidity maker are
/// expected churn: they stay visible at INFO and get dedicated counters, while
/// every other engine rejection remains WARN.
fn log_engine_rejection(
    intent: &OrderIntent,
    response: &MatchEngineResponse,
) -> Option<RejectReason> {
    let event = response
        .events
        .iter()
        .find(|event| event.kind == MatchEventKind::Rejected);
    let reason = event.and_then(|event| event.reason);
    let price = event.map_or(intent.engine_order.price, |event| event.price);
    let volume = event.map_or(intent.engine_order.volume, |event| event.volume);
    if is_expected_crossing_rejection(reason) {
        info!(
            order_id = %intent.id,
            reason = ?reason,
            error = response.error.as_deref(),
            price = %price,
            volume = %volume,
            "perp engine rejected an expected crossing order"
        );
    } else {
        warn!(
            order_id = %intent.id,
            reason = ?reason,
            error = response.error.as_deref(),
            price = %price,
            volume = %volume,
            "perp engine rejected the order"
        );
    }
    reason
}

fn count_rejection(applied: &mut Applied, reason: Option<RejectReason>) {
    match reason {
        Some(RejectReason::AmendWouldCross) => applied.rejected_amend_would_cross += 1,
        Some(RejectReason::PostOnlyWouldCross) => applied.rejected_post_only_would_cross += 1,
        _ => applied.rejected_unexpected += 1,
    }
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

/// One-line helper used by the binary for a target mapping.
pub fn target_map(entries: &[(TargetId, EngineTarget)]) -> HashMap<TargetId, EngineTarget> {
    entries.iter().cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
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

    #[derive(Clone, Default)]
    struct CaptureWriter(Arc<Mutex<Vec<u8>>>);

    impl CaptureWriter {
        fn contents(&self) -> String {
            String::from_utf8_lossy(&self.0.lock().unwrap()).into_owned()
        }
    }

    impl std::io::Write for CaptureWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn capture_logs(run: impl FnOnce()) -> String {
        let writer = CaptureWriter::default();
        let sink = writer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .without_time()
            .with_ansi(false)
            .with_writer(move || sink.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, run);
        writer.contents()
    }

    fn capture_logs_result<T>(run: impl FnOnce() -> T) -> T {
        let writer = CaptureWriter::default();
        let sink = writer.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_max_level(tracing::Level::TRACE)
            .without_time()
            .with_ansi(false)
            .with_writer(move || sink.clone())
            .finish();
        tracing::subscriber::with_default(subscriber, run)
    }

    fn test_intent() -> OrderIntent {
        OrderIntent {
            id: 11,
            client_key: 1,
            user: 7,
            instrument: 1,
            side: crate::types::OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            filled_volume: Fixed::ZERO,
            reduce_only: false,
            leverage: 10,
            hold_id: 1,
            hold_asset: 2,
            hold_amount: Fixed::from_units(20),
            state: OrderState::Open,
            cancel_pending: false,
            pending_amend: None,
            engine_id: Some(1),
            engine_sequence: Some(5),
            cell: 0,
            decision_id: None,
            engine_order: Order::new(
                OrderSide::Buy,
                Fixed::from_units(100),
                Fixed::from_units(2),
                0,
            ),
            created_seq: 1,
            updated_seq: 2,
        }
    }

    fn test_prepared(kind: OutboxKind) -> Prepared {
        Prepared {
            record: OutboxRecord {
                order_id: 11,
                kind,
                state: crate::types::OutboxState::Pending,
                attempts: 0,
                seq: 1,
            },
            intent: test_intent(),
            target: 1,
            request: MatchEngineRequest::Batch {
                requests: Vec::new(),
            },
        }
    }

    #[test]
    fn expected_crossing_rejections_log_info_and_unexpected_log_warn() {
        let intent = test_intent();
        let expected = capture_logs(|| {
            let reason = log_engine_rejection(&intent, &rejected(RejectReason::AmendWouldCross));
            assert_eq!(reason, Some(RejectReason::AmendWouldCross));
        });
        assert!(expected.contains("INFO"), "{expected}");
        assert!(
            expected.contains("perp engine rejected an expected crossing order"),
            "{expected}"
        );
        assert!(expected.contains("AmendWouldCross"), "{expected}");

        let unexpected = capture_logs(|| {
            let reason = log_engine_rejection(&intent, &rejected(RejectReason::InvalidOrder));
            assert_eq!(reason, Some(RejectReason::InvalidOrder));
        });
        assert!(unexpected.contains("WARN"), "{unexpected}");
        assert!(
            unexpected.contains("perp engine rejected the order"),
            "{unexpected}"
        );
        assert!(unexpected.contains("InvalidOrder"), "{unexpected}");
    }

    #[test]
    fn apply_response_counts_expected_and_unexpected_rejections() {
        for (reason, amend, post_only, unexpected) in [
            (RejectReason::AmendWouldCross, 1, 0, 0),
            (RejectReason::PostOnlyWouldCross, 0, 1, 0),
            (RejectReason::InvalidOrder, 0, 0, 1),
        ] {
            let item = test_prepared(OutboxKind::Amend);
            let mut commands = Vec::new();
            let applied = capture_logs_result(|| {
                apply_response(&item, &rejected(reason), 1, 0, &mut commands)
            });
            assert_eq!(applied.rejected, 1);
            assert_eq!(applied.rejected_amend_would_cross, amend);
            assert_eq!(applied.rejected_post_only_would_cross, post_only);
            assert_eq!(applied.rejected_unexpected, unexpected);
            assert_eq!(commands.len(), 1, "reason={reason:?}");
        }
    }

    #[test]
    fn status_snapshot_tracks_rejection_counts() {
        let snapshot = DispatchSnapshot {
            worker: 3,
            cell: 1,
            stats: DispatchStats {
                rejected_amend_would_cross: 180,
                rejected_post_only_would_cross: 115,
                rejected_unexpected: 2,
                rejected: 297,
                ..DispatchStats::default()
            },
        };
        let text = snapshot.prometheus_text();
        assert!(text.contains("perp_dispatcher_rejected_amend_would_cross_total 180"));
        assert!(text.contains("perp_dispatcher_rejected_post_only_would_cross_total 115"));
        assert!(text.contains("perp_dispatcher_rejected_unexpected_total 2"));
        assert!(text.contains("perp_dispatcher_rejected_total 297"));
    }

    #[test]
    fn cancel_order_not_found_settles_the_intent() {
        assert!(cancel_order_missing(&rejected(RejectReason::OrderNotFound)));
    }

    #[test]
    fn other_rejections_are_not_order_not_found() {
        assert!(!cancel_order_missing(&rejected(RejectReason::InvalidOrder)));
    }

    #[test]
    fn a_cancel_request_uses_the_pending_amended_price() {
        let intent = OrderIntent {
            id: 1,
            client_key: 1,
            user: 7,
            instrument: 1,
            side: crate::types::OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            filled_volume: Fixed::ZERO,
            reduce_only: false,
            leverage: 10,
            hold_id: 1,
            hold_asset: 2,
            hold_amount: Fixed::from_units(20),
            state: OrderState::Open,
            cancel_pending: true,
            pending_amend: Some(crate::types::PendingAmend {
                new_price: Fixed::from_units(101),
                new_volume: Fixed::from_units(1),
                target_hold: Fixed::from_units(11),
                previous_price: Fixed::from_units(100),
                previous_volume: Fixed::from_units(2),
                previous_hold: Fixed::from_units(20),
                delta_hold: Fixed::ZERO,
                release_pending: Fixed::from_units(9),
            }),
            engine_id: Some(1),
            engine_sequence: Some(5),
            cell: 0,
            decision_id: None,
            engine_order: Order::new(
                OrderSide::Buy,
                Fixed::from_units(100),
                Fixed::from_units(2),
                0,
            ),
            created_seq: 1,
            updated_seq: 2,
        };
        let request = batch_request(&intent, OutboxKind::Cancel).expect("cancel request");
        match request {
            MatchEngineRequest::Cancel { order, .. } => {
                assert_eq!(order.price, Fixed::from_units(101));
                assert_eq!(order.sequence, 5);
            }
            other => panic!("unexpected cancel request: {other:?}"),
        }
    }
}
