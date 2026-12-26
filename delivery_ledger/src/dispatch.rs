//! Delivery outbox dispatcher: the sole engine writer for delivery intents.
//!
//! It claims a bounded pending `Submit`/`Cancel`/`Amend` page through the
//! ledger's replicated `ClaimOutbox` lease, rebuilds each engine request from
//! the stored `OrderIntent::engine_order`, coalesces records by target into an
//! engine `Batch`, and commits the resulting bind/reject/cancel commands in one
//! ledger `Batch`. The deterministic client keys make duplicate dispatch safe
//! even when a lease expires mid-write. Engine fee rates are forced to zero:
//! delivery fees are computed in base coin by the ledger from the contract
//! spec.

use std::collections::HashMap;
use std::collections::HashSet;
use std::fmt;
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
use matchengine_raft::order_book::Fixed;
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
use crate::client::DeliveryLedgerClient;
use crate::types::ContractId;
use crate::types::DeliveryCommand;
use crate::types::OrderIntent;
use crate::types::OrderState;
use crate::types::OrderView;
use crate::types::OutboxKind;
use crate::types::OutboxRecord;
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

pub struct DeliveryDispatcher {
    ledger: DeliveryLedgerClient,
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
    /// Immutable contract -> engine target mappings resolved on first use.
    contract_targets: HashMap<ContractId, TargetId>,
    stats: DispatchStats,
}

impl DeliveryDispatcher {
    pub fn new(
        ledger: DeliveryLedgerClient,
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
            cell: 0,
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

    pub fn await_pending(&self) -> Duration {
        self.await_pending
    }

    pub fn worker(&self) -> u64 {
        self.worker
    }

    /// Sets the replicated owner cell this dispatcher records on every bind.
    pub fn with_cell(mut self, cell: u32) -> Self {
        self.cell = cell;
        self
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
        let target_filter: Vec<TargetId> = self.targets.keys().copied().collect();
        let records = match self.claimable_page(&target_filter).await {
            Ok(records) => records,
            Err(ClientError::Status(status)) if status.code() == tonic::Code::Unimplemented => {
                // Older delivery ledgers expose only the pending page. Keep the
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
                                "delivery dispatcher could not read pending outbox; retrying with backoff"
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
                        "delivery dispatcher could not claim outbox; retrying with backoff"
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
                "delivery dispatcher outbox claim recovered"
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
        // record, then resolve any unseen contract mappings concurrently.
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
                    "delivery dispatcher batched order read returned an unexpected count"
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
                        "delivery dispatcher could not read claimed orders; retrying with backoff"
                    );
                }
                sleep(self.claim_backoff.next_delay()).await;
                return;
            }
        };
        let views_by_order: HashMap<_, Option<OrderView>> =
            order_ids.into_iter().zip(views).collect();
        let missing_contracts: HashSet<ContractId> = views_by_order
            .values()
            .flatten()
            .map(|view| view.order.contract)
            .filter(|contract| !self.contract_targets.contains_key(contract))
            .collect();
        if !missing_contracts.is_empty() {
            let ledger = &self.ledger;
            let reads = missing_contracts.into_iter().map(move |contract| {
                let ledger = ledger;
                async move { (contract, ledger.contract(contract).await) }
            });
            for (contract, result) in futures::future::join_all(reads).await {
                match result {
                    Ok(Some(spec)) => {
                        self.contract_targets.insert(contract, spec.target);
                    }
                    Ok(None) => {}
                    Err(error) => {
                        self.stats.failures += 1;
                        if let Some(notice) = self.prepare_failures.fail() {
                            warn!(
                                %error,
                                contract,
                                attempts = notice.attempts,
                                elapsed_ms = notice.elapsed_ms,
                                suppressed = notice.suppressed,
                                "delivery dispatcher could not read a contract"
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
                            "delivery dispatcher record preparation recovered"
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
                            "delivery dispatcher record preparation recovered"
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
                            "delivery dispatcher could not prepare a record"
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
                    warn!("delivery ledger has no AwaitPending RPC; falling back to idle polling");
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

    async fn dispatch_group(&mut self, target: TargetId, prepared: &[Prepared]) {
        if prepared.is_empty() {
            return;
        }
        let Some(client) = self.targets.get_mut(&target) else {
            self.stats.failures += 1;
            warn!(
                target,
                "no engine configured for a prepared delivery record"
            );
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
                        "delivery engine dispatch recovered"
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
                        "batched delivery engine dispatch failed; retrying with backoff"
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
                "delivery engine batch returned an unexpected response count"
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
                                "delivery engine dispatch recovered"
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
                                "per-record delivery engine dispatch failed"
                            );
                        }
                        continue;
                    }
                };
                let applied = apply_response(item, &response, engine_id, self.cell, &mut commands);
                self.stats.submitted += applied.submitted;
                self.stats.rejected += applied.rejected;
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
            self.stats.cancelled += applied.cancelled;
            self.stats.amended += applied.amended;
        }
        self.submit_commands(commands).await;
    }

    async fn submit_commands(&mut self, commands: Vec<DeliveryCommand>) {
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
                                    "delivery ledger dispatch command failed; retrying"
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
                    .submit(&DeliveryCommand::Batch { commands })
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
                        warn!(
                            "delivery ledger dispatch batch returned an unexpected response count"
                        );
                    }
                    Err(error) => {
                        self.stats.failures += 1;
                        if let Some(notice) = self.ledger_failures.fail() {
                            warn!(
                                %error,
                                attempts = notice.attempts,
                                elapsed_ms = notice.elapsed_ms,
                                suppressed = notice.suppressed,
                                "delivery ledger dispatch batch failed; retrying individually"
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
                "delivery ledger dispatch recovered"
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
    cell: u32,
    commands: &mut Vec<DeliveryCommand>,
) -> Applied {
    let mut applied = Applied::default();
    match item.record.kind {
        OutboxKind::Submit => {
            if response.error.is_some() || place_rejected(response) {
                log_engine_rejection(&item.intent, response);
                commands.push(DeliveryCommand::RejectDeliveryOrder {
                    order_id: item.intent.id,
                });
                applied.rejected = 1;
            } else if let Some(sequence) = response.sequence {
                commands.push(DeliveryCommand::BindDeliveryOrder {
                    order_id: item.intent.id,
                    engine_id,
                    engine_sequence: sequence,
                    cell,
                });
                if let Some(terminal) = terminal_without_fill(response, sequence) {
                    match terminal {
                        OrderState::Cancelled => {
                            commands.push(DeliveryCommand::CancelDeliveryOrder {
                                order_id: item.intent.id,
                            });
                        }
                        OrderState::Expired => {
                            commands.push(DeliveryCommand::ExpireDeliveryOrder {
                                order_id: item.intent.id,
                            });
                        }
                        _ => {}
                    }
                }
                applied.submitted = 1;
            } else {
                commands.push(DeliveryCommand::RejectDeliveryOrder {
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
                commands.push(DeliveryCommand::CancelDeliveryOrder {
                    order_id: item.intent.id,
                });
                applied.cancelled = 1;
            }
        }
        OutboxKind::Amend => {
            if response.error.is_some() || has_rejected(response) {
                log_engine_rejection(&item.intent, response);
                commands.push(DeliveryCommand::RejectAmend {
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
                commands.push(DeliveryCommand::AckAmendDispatch {
                    order_id: item.intent.id,
                });
                if let Some(sequence) =
                    amended_sequence(response, item.intent.engine_sequence.unwrap_or(0))
                    && item.intent.engine_sequence != Some(sequence)
                {
                    commands.push(DeliveryCommand::BindDeliveryOrder {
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
            // Delivery fees are charged in base coin by the ledger from the
            // contract spec; the engine order itself must charge no fee.
            order.maker_fee_rate = Fixed::ZERO;
            order.taker_fee_rate = Fixed::ZERO;
            Some(MatchEngineRequest::Place {
                order,
                client_order_id: Some(format!("delivery-intent:{}", intent.id)),
            })
        }
        OutboxKind::Cancel => {
            let mut order = intent.engine_order;
            order.owner_id = Some(intent.user);
            order.sequence = intent.engine_sequence.unwrap_or(0);
            order.maker_fee_rate = Fixed::ZERO;
            order.taker_fee_rate = Fixed::ZERO;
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
                    "delivery-cancel:{}:{}",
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
            order.maker_fee_rate = Fixed::ZERO;
            order.taker_fee_rate = Fixed::ZERO;
            Some(MatchEngineRequest::Amend {
                order,
                price: Some(pending.new_price),
                volume: Some(pending.new_volume),
                client_request_id: Some(format!(
                    "delivery-amend:{}:{}:{}:{}",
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

/// Surface the engine's rejection reason in the dispatcher log. The ledger
/// intent only records the terminal state, so the reason would otherwise be
/// lost to operators.
fn log_engine_rejection(intent: &OrderIntent, response: &MatchEngineResponse) {
    let event = response
        .events
        .iter()
        .find(|event| event.kind == MatchEventKind::Rejected);
    warn!(
        order_id = %intent.id,
        reason = ?event.and_then(|event| event.reason),
        error = response.error.as_deref(),
        price = %event.map_or(intent.engine_order.price, |event| event.price),
        volume = %event.map_or(intent.engine_order.volume, |event| event.volume),
        "delivery engine rejected the order"
    );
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

    #[test]
    fn a_cancel_request_uses_the_pending_amended_price() {
        let intent = OrderIntent {
            id: 1,
            client_key: 1,
            user: 7,
            contract: 1,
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

    #[test]
    fn submit_request_zeroes_engine_fee_rates() {
        let mut engine_order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(2),
            0,
        );
        engine_order.maker_fee_rate = "0.001".parse().unwrap();
        engine_order.taker_fee_rate = "0.002".parse().unwrap();
        let intent = OrderIntent {
            id: 1,
            client_key: 1,
            user: 7,
            contract: 1,
            side: crate::types::OrderSide::Buy,
            price: Fixed::from_units(100),
            volume: Fixed::from_units(2),
            filled_volume: Fixed::ZERO,
            reduce_only: false,
            leverage: 10,
            hold_id: 1,
            hold_asset: 2,
            hold_amount: Fixed::from_units(20),
            state: OrderState::PendingSubmit,
            cancel_pending: false,
            pending_amend: None,
            engine_id: None,
            engine_sequence: None,
            cell: 0,
            decision_id: None,
            engine_order,
            created_seq: 1,
            updated_seq: 2,
        };
        let request = batch_request(&intent, OutboxKind::Submit).expect("submit request");
        match request {
            MatchEngineRequest::Place { order, .. } => {
                assert_eq!(order.maker_fee_rate, Fixed::ZERO);
                assert_eq!(order.taker_fee_rate, Fixed::ZERO);
            }
            other => panic!("unexpected submit request: {other:?}"),
        }
    }
}
