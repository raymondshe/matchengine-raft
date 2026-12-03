//! Outbox dispatcher for order intents.
//!
//! The BFF has an inline dispatcher for latency; this worker is the recovery
//! path when the BFF dies after `PlaceIntent`, `CancelIntent` or `AmendIntent`.
//! It reads committed `PendingOutbox` records, rebuilds the original engine
//! order from the intent payload, calls the gRPC `MatchEngineApi` with a
//! deterministic client id and appends `BindOrder`/`RejectOrder` or the amend
//! confirmation.
//!
//! Duplicate dispatchers are safe: the engine dedupes by the deterministic
//! client/request id and the ledger dedupes binds, rejects and confirms.

use std::collections::HashMap;
use std::fmt;
use std::time::Duration;
use std::time::Instant;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use matchengine_raft::match_result::MatchEventKind;
use matchengine_raft::network::grpc::MAX_MESSAGE_SIZE;
use matchengine_raft::network::grpc::app::EngineWriteResult;
use matchengine_raft::network::grpc::app::decode_engine_write_result;
use matchengine_raft::network::grpc::pb::WriteCommand;
use matchengine_raft::network::grpc::pb::match_engine_api_client::MatchEngineApiClient;
use matchengine_raft::network::raft_addr_from_http;
use matchengine_raft::store::MatchEngineRequest;
use tokio::time::sleep;
use tonic::transport::Channel;
use tonic::transport::Endpoint;
use tracing::warn;

use crate::client::ClientError;
use crate::client::LedgerClient;
use crate::types::LedgerCommand;
use crate::types::OrderIntent;
use crate::types::OutboxKind;
use crate::types::OutboxRecord;
use crate::types::OutboxState;
use crate::types::engine_amend_key;
use crate::types::engine_cancel_key;

const RPC_TIMEOUT: Duration = Duration::from_secs(5);
const DEFAULT_LEASE_MS: u64 = 30_000;

/// Stable-ish default worker id for a dispatcher process. The hostname makes
/// replicas distinct; the pid keeps two local processes apart across restarts.
pub fn default_worker_id() -> u64 {
    let hostname = std::env::var("HOSTNAME").unwrap_or_default();
    let seed = format!("{hostname}:{}", std::process::id());
    let hash = blake3::hash(seed.as_bytes());
    u64::from_le_bytes(hash.as_bytes()[..8].try_into().expect("8-byte hash")).max(1)
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis().min(u128::from(u64::MAX)) as u64)
        .unwrap_or(0)
}

/// The identity the engine gave the order after an amendment.
///
/// `EngineWriteResult.response.sequence` is the sequence consumed by the amend
/// request; a same-price reduction keeps the resting order's sequence, and a
/// move re-inserts it under a new one. Only the `Amended` event carries the
/// order's final identity.
fn amended_sequence(result: &EngineWriteResult, old_sequence: u64) -> Option<u64> {
    let mut current = old_sequence;
    let mut found = false;
    for event in &result.response.events {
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

/// A placement is rejected when the engine assigns it a sequence and emits a
/// `Rejected` event for that same sequence. The response `error` field is not
/// set for an application-level rejection (FOK, post-only, stop would trigger),
/// so both checks are required before binding.
fn place_rejected(result: &EngineWriteResult) -> bool {
    result.response.sequence.is_some_and(|sequence| {
        result
            .response
            .events
            .iter()
            .any(|event| event.kind == MatchEventKind::Rejected && event.order_sequence == sequence)
    })
}

/// An amendment rejection carries a `Rejected` event without setting
/// `response.error`; the event is the authority.
fn amend_rejected(result: &EngineWriteResult) -> bool {
    result
        .response
        .events
        .iter()
        .any(|event| event.kind == MatchEventKind::Rejected)
}

/// One engine address for a ledger target.
#[derive(Debug, Clone)]
pub struct EngineTarget {
    /// Engine HTTP/member address; the gRPC port is derived as port + 1000.
    pub http_addr: String,
    /// Raft node id used by the engine client idempotency namespace.
    pub engine_id: u64,
}

pub struct TargetClient {
    target: EngineTarget,
    grpc_addr: String,
    client: MatchEngineApiClient<Channel>,
}

impl TargetClient {
    pub fn new(target: EngineTarget) -> Result<Self, DispatchError> {
        let grpc_addr = raft_addr_from_http(&target.http_addr)
            .map_err(|error| DispatchError::Config(error.to_string()))?;
        let endpoint = Endpoint::from_shared(format!("http://{grpc_addr}"))
            .map_err(|error| DispatchError::Config(error.to_string()))?
            .timeout(RPC_TIMEOUT)
            .connect_timeout(RPC_TIMEOUT);
        Ok(Self {
            target,
            grpc_addr,
            client: MatchEngineApiClient::new(endpoint.connect_lazy())
                .max_decoding_message_size(MAX_MESSAGE_SIZE)
                .max_encoding_message_size(MAX_MESSAGE_SIZE),
        })
    }

    fn set_http_addr(&mut self, http_addr: String) -> Result<(), DispatchError> {
        let grpc_addr = raft_addr_from_http(&http_addr)
            .map_err(|error| DispatchError::Config(error.to_string()))?;
        let endpoint = Endpoint::from_shared(format!("http://{grpc_addr}"))
            .map_err(|error| DispatchError::Config(error.to_string()))?
            .timeout(RPC_TIMEOUT)
            .connect_timeout(RPC_TIMEOUT);
        self.target.http_addr = http_addr;
        self.grpc_addr = grpc_addr;
        self.client = MatchEngineApiClient::new(endpoint.connect_lazy())
            .max_decoding_message_size(MAX_MESSAGE_SIZE)
            .max_encoding_message_size(MAX_MESSAGE_SIZE);
        Ok(())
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
}

fn leader_addr(status: &tonic::Status) -> Option<String> {
    status
        .metadata()
        .get("leader-addr")
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DispatchStats {
    pub scanned: u64,
    pub submitted: u64,
    pub cancelled: u64,
    pub amended: u64,
    pub rejected: u64,
    pub quarantined: u64,
    pub failures: u64,
}

pub struct Dispatcher {
    ledger: LedgerClient,
    targets: HashMap<u64, TargetClient>,
    page_limit: u32,
    idle: Duration,
    worker_id: u64,
    lease_ms: u64,
    /// Wait before a newly seen Submit/Cancel/Amend record is dispatched.
    /// The BFF normally completes the inline engine call and the ledger
    /// bind/confirm within this window; the engine dedupe key makes a late
    /// duplicate safe, but the extra Raft entry is expensive.
    grace: Duration,
    /// Stop retrying a Pending record once it is this many ledger sequences
    /// behind the current applied sequence. 0 disables the guard. This keeps a
    /// stuck intent inside the engine's 262,144-entry submission dedupe window.
    quarantine_after_seqs: u64,
    seen: HashMap<(u128, OutboxKind), Instant>,
    deferred: Vec<(Instant, OutboxRecord)>,
    last_attempt: HashMap<(u128, OutboxKind), Instant>,
    stats: DispatchStats,
}

impl Dispatcher {
    pub fn new(
        ledger: LedgerClient,
        targets: HashMap<u64, EngineTarget>,
        page_limit: u32,
        idle: Duration,
    ) -> Result<Self, DispatchError> {
        let mut clients = HashMap::with_capacity(targets.len());
        for (target, config) in targets {
            clients.insert(target, TargetClient::new(config)?);
        }
        Ok(Self {
            ledger,
            targets: clients,
            page_limit,
            idle,
            worker_id: default_worker_id(),
            lease_ms: DEFAULT_LEASE_MS,
            grace: Duration::from_millis(2_000),
            quarantine_after_seqs: 100_000,
            seen: HashMap::new(),
            deferred: Vec::new(),
            last_attempt: HashMap::new(),
            stats: DispatchStats::default(),
        })
    }

    /// Overrides the advisory lease identity and duration. A lease must outlive
    /// one dispatch attempt (bounded by the engine RPC timeout and retries) or
    /// another replica can duplicate the call before the first one completes.
    pub fn with_lease(mut self, worker_id: u64, lease_ms: u64) -> Self {
        self.worker_id = worker_id.max(1);
        self.lease_ms = lease_ms.max(1);
        self
    }

    /// Sets how long a newly observed outbox record is left to the inline BFF
    /// before this worker may dispatch it.
    pub fn with_grace(mut self, grace_ms: u64) -> Self {
        self.grace = Duration::from_millis(grace_ms);
        self
    }

    /// Sets the quarantine threshold in ledger sequences; 0 disables it.
    pub fn with_quarantine_after(mut self, sequences: u64) -> Self {
        self.quarantine_after_seqs = sequences;
        self
    }

    pub fn worker_id(&self) -> u64 {
        self.worker_id
    }

    pub fn stats(&self) -> DispatchStats {
        self.stats
    }

    /// Claims one page of pending outbox records and dispatches them.
    ///
    /// The claim distributes records across dispatcher replicas; it is not a
    /// correctness barrier. If a worker dies, its leases expire and another
    /// replica retries the same records. The engine client-order id and the
    /// ledger bind/reject commands make the retry idempotent.
    pub async fn run_once(&mut self) -> Result<usize, DispatchError> {
        let mut targets = self.targets.keys().copied().collect::<Vec<_>>();
        targets.sort_unstable();
        let records = match self
            .ledger
            .claim_outbox(
                self.worker_id,
                unix_ms(),
                self.lease_ms,
                self.page_limit,
                &targets,
            )
            .await
        {
            Ok(records) => records,
            // Rolling upgrade compatibility: an older ledger has no claim RPC.
            // Fall back to the shared pending page; dispatch stays idempotent.
            Err(ClientError::Status(status)) if status.code() == tonic::Code::Unimplemented => self
                .ledger
                .pending_outbox(self.page_limit)
                .await
                .map_err(ledger_error)?,
            Err(error) => return Err(ledger_error(error)),
        };
        let scanned = records.len();
        let now = Instant::now();
        let mut dispatched = 0usize;
        let mut due = Vec::new();
        self.deferred.retain(|(at, record)| {
            if *at <= now {
                due.push(*record);
                false
            } else {
                true
            }
        });
        for record in due {
            if self.dispatch_one(record).await {
                dispatched = dispatched.saturating_add(1);
            }
        }
        for record in records {
            let key = (record.order_id, record.kind);
            let first = *self.seen.entry(key).or_insert(now);
            if now.duration_since(first) < self.grace {
                // The inline BFF usually binds/confirms within this window.
                // Keep the claimed record and retry it after the grace instead
                // of issuing a duplicate engine request now.
                if !self.deferred.iter().any(|(_, pending)| {
                    pending.order_id == record.order_id && pending.kind == record.kind
                }) {
                    self.deferred.push((first + self.grace, record));
                }
                continue;
            }
            if self.dispatch_one(record).await {
                dispatched = dispatched.saturating_add(1);
            }
        }
        self.seen
            .retain(|_, seen| now.duration_since(*seen) < Duration::from_secs(300));
        self.stats.scanned = self.stats.scanned.saturating_add(scanned as u64);
        Ok(dispatched)
    }

    async fn dispatch_one(&mut self, record: OutboxRecord) -> bool {
        let key = (record.order_id, record.kind);
        if let Some(last) = self.last_attempt.get(&key)
            && last.elapsed() < Duration::from_secs(1)
        {
            return false;
        }
        self.last_attempt.insert(key, Instant::now());
        if let Err(error) = self.dispatch(record).await {
            self.stats.failures = self.stats.failures.saturating_add(1);
            warn!(
                ?error,
                order = record.order_id,
                "ledger outbox dispatch failed"
            );
        }
        true
    }

    async fn dispatch(&mut self, record: OutboxRecord) -> Result<(), DispatchError> {
        let Some(view) = self
            .ledger
            .order(record.order_id)
            .await
            .map_err(ledger_error)?
        else {
            return Ok(());
        };
        // The inline BFF may have bound, confirmed or cancelled this record
        // while it sat in our deferred queue. Only the record that is still
        // pending is ours to dispatch.
        let pending = match record.kind {
            OutboxKind::Submit => view.submit == OutboxState::Pending,
            OutboxKind::Cancel => view.cancel == Some(OutboxState::Pending),
            OutboxKind::Amend => view.amend == Some(OutboxState::Pending),
        };
        if !pending {
            return Ok(());
        }
        let intent = view.order;
        if intent.state.is_terminal() {
            return Ok(());
        }
        if self.quarantine_after_seqs > 0 {
            let current = self.ledger.last_seq();
            if record.seq.saturating_add(self.quarantine_after_seqs) <= current {
                let reason = format!(
                    "outbox seq {} is at least {} behind ledger seq {}; engine dedupe window may evict the intent",
                    record.seq, self.quarantine_after_seqs, current
                );
                let _ = self
                    .ledger
                    .submit(&LedgerCommand::QuarantineOutbox {
                        order_id: record.order_id,
                        kind: record.kind,
                        reason,
                    })
                    .await;
                self.stats.quarantined = self.stats.quarantined.saturating_add(1);
                return Ok(());
            }
        }
        let mut target = self.targets.remove(&intent.target).ok_or_else(|| {
            DispatchError::Config(format!(
                "no engine mapping for ledger target {}",
                intent.target
            ))
        })?;
        let result = match record.kind {
            OutboxKind::Submit => self.submit(&mut target, intent).await,
            OutboxKind::Cancel => self.cancel(&mut target, intent).await,
            OutboxKind::Amend => self.amend(&mut target, intent).await,
        };
        self.targets.insert(intent.target, target);
        result
    }

    async fn submit(
        &mut self,
        target: &mut TargetClient,
        intent: OrderIntent,
    ) -> Result<(), DispatchError> {
        let request = MatchEngineRequest::Place {
            order: intent.engine_order,
            client_order_id: Some(format!("intent:{}", intent.id)),
        };
        match target.write(&request).await {
            Ok(result) => {
                if result.response.error.is_some() || place_rejected(&result) {
                    // An application rejection never rests. Do not bind the
                    // assigned sequence: the ledger intent must stay rejected
                    // and release its hold, matching the inline BFF path.
                    let _ = self
                        .ledger
                        .submit(&LedgerCommand::RejectOrder {
                            order_id: intent.id,
                        })
                        .await;
                    self.stats.rejected = self.stats.rejected.saturating_add(1);
                    return Ok(());
                }
                if let Some(sequence) = result.response.sequence {
                    let _ = self
                        .ledger
                        .submit(&LedgerCommand::BindOrder {
                            order_id: intent.id,
                            engine_id: target.target.engine_id,
                            engine_sequence: sequence,
                        })
                        .await;
                }
                self.stats.submitted = self.stats.submitted.saturating_add(1);
                Ok(())
            }
            Err(DispatchError::Definite(_)) => {
                let _ = self
                    .ledger
                    .submit(&LedgerCommand::RejectOrder {
                        order_id: intent.id,
                    })
                    .await;
                self.stats.rejected = self.stats.rejected.saturating_add(1);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    async fn cancel(
        &mut self,
        target: &mut TargetClient,
        intent: OrderIntent,
    ) -> Result<(), DispatchError> {
        let mut order = intent.engine_order;
        order.sequence = intent.engine_sequence.unwrap_or(0);
        order.price = intent.price;
        let request = MatchEngineRequest::Cancel {
            client_request_id: Some(engine_cancel_key(&order, intent.id)),
            order,
        };
        match target.write(&request).await {
            Ok(result) if result.response.error.is_none() => {
                self.stats.cancelled = self.stats.cancelled.saturating_add(1);
                Ok(())
            }
            Ok(_) => Ok(()),
            Err(DispatchError::Definite(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    async fn amend(
        &mut self,
        target: &mut TargetClient,
        intent: OrderIntent,
    ) -> Result<(), DispatchError> {
        let Some(pending) = intent.pending_amend else {
            return Ok(());
        };
        let mut order = intent.engine_order;
        order.sequence = intent.engine_sequence.unwrap_or(0);
        order.price = intent.price;
        let request = MatchEngineRequest::Amend {
            order,
            price: Some(pending.new_price),
            volume: Some(pending.new_volume),
            client_request_id: Some(engine_amend_key(
                &order,
                intent.id,
                Some(pending.new_price),
                Some(pending.new_volume),
            )),
        };
        match target.write(&request).await {
            Ok(result) => {
                if result.response.error.is_some() || amend_rejected(&result) {
                    let _ = self
                        .ledger
                        .submit(&LedgerCommand::RejectAmend {
                            order_id: intent.id,
                        })
                        .await;
                    self.stats.rejected = self.stats.rejected.saturating_add(1);
                } else {
                    let _ = self
                        .ledger
                        .submit(&LedgerCommand::ConfirmAmend {
                            order_id: intent.id,
                        })
                        .await;
                    if let Some(sequence) =
                        amended_sequence(&result, intent.engine_sequence.unwrap_or(0))
                        && intent.engine_sequence != Some(sequence)
                    {
                        let _ = self
                            .ledger
                            .submit(&LedgerCommand::BindOrder {
                                order_id: intent.id,
                                engine_id: target.target.engine_id,
                                engine_sequence: sequence,
                            })
                            .await;
                    }
                    self.stats.amended = self.stats.amended.saturating_add(1);
                }
                Ok(())
            }
            Err(DispatchError::Definite(_)) => {
                let _ = self
                    .ledger
                    .submit(&LedgerCommand::RejectAmend {
                        order_id: intent.id,
                    })
                    .await;
                self.stats.rejected = self.stats.rejected.saturating_add(1);
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    pub async fn run_until<F>(&mut self, shutdown: F)
    where
        F: std::future::Future<Output = ()> + Send,
    {
        tokio::pin!(shutdown);
        loop {
            tokio::select! {
                () = &mut shutdown => break,
                result = self.run_once() => match result {
                    Ok(0) => sleep(self.idle).await,
                    Ok(_) => {}
                    Err(error) => {
                        warn!(?error, "ledger dispatcher poll failed");
                        sleep(self.idle).await;
                    }
                }
            }
        }
    }
}

#[derive(Debug)]
pub enum DispatchError {
    Definite(String),
    Unknown(String),
    Ledger(String),
    Config(String),
}

impl fmt::Display for DispatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Definite(message) => write!(f, "engine rejected: {message}"),
            Self::Unknown(message) => write!(f, "engine outcome unknown: {message}"),
            Self::Ledger(message) => write!(f, "ledger: {message}"),
            Self::Config(message) => write!(f, "dispatcher config: {message}"),
        }
    }
}

impl std::error::Error for DispatchError {}

fn ledger_error(error: ClientError) -> DispatchError {
    DispatchError::Ledger(error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    use matchengine_raft::match_result::EventId;
    use matchengine_raft::match_result::MatchEvent;
    use matchengine_raft::order_book::Fixed;
    use matchengine_raft::order_book::OrderSide;
    use matchengine_raft::order_book::VolumeUnit;
    use matchengine_raft::store::MatchEngineResponse;

    fn amended_event(previous: u64, current: u64) -> MatchEvent {
        MatchEvent {
            event_id: EventId {
                log_index: 1,
                ordinal: 0,
            },
            kind: MatchEventKind::Amended,
            order_sequence: current,
            side: OrderSide::Buy,
            counterparty_sequence: None,
            previous_sequence: Some(previous),
            price: Fixed::from_units(1),
            volume: Fixed::from_units(1),
            quote_volume: Fixed::ZERO,
            volume_unit: VolumeUnit::Base,
            taker_fee_asset: None,
            maker_fee_asset: None,
            taker_fee: Fixed::ZERO,
            maker_fee: Fixed::ZERO,
            error: Default::default(),
            reason: None,
        }
    }

    fn result_with(events: Vec<MatchEvent>, sequence: u64) -> EngineWriteResult {
        EngineWriteResult {
            log_index: 1,
            response: MatchEngineResponse {
                sequence: Some(sequence),
                events: events.into(),
                ..Default::default()
            },
        }
    }

    fn rejected_event(sequence: u64) -> MatchEvent {
        let mut event = amended_event(sequence, sequence);
        event.kind = MatchEventKind::Rejected;
        event.previous_sequence = None;
        event
    }

    #[test]
    fn dispatcher_detects_application_rejections_without_response_error() {
        let rejected = result_with(vec![rejected_event(7)], 7);
        assert!(place_rejected(&rejected));
        assert!(amend_rejected(&rejected));

        // A place rejection is keyed by the assigned sequence; an amend
        // rejection is any rejected event in the amend response.
        let other_sequence = result_with(vec![rejected_event(8)], 7);
        assert!(!place_rejected(&other_sequence));
        assert!(amend_rejected(&other_sequence));

        let accepted = result_with(Vec::new(), 7);
        assert!(!place_rejected(&accepted));
        assert!(!amend_rejected(&accepted));
    }

    #[test]
    fn amend_binding_uses_the_amended_event_identity() {
        // The amend request consumes its own sequence (2,860,290); a same-price
        // reduction keeps the resting order at 2,860,289.
        let same_price = result_with(vec![amended_event(2_860_289, 2_860_289)], 2_860_290);
        assert_eq!(Some(2_860_289), amended_sequence(&same_price, 2_860_289));

        // A price change re-inserts the order under a new sequence.
        let moved = result_with(vec![amended_event(10, 11)], 11);
        assert_eq!(Some(11), amended_sequence(&moved, 10));
    }
}
