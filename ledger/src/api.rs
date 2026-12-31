//! Internal gRPC ledger API.
//!
//! The protobuf envelope carries a `bytes` field; the command/response body is
//! the versioned postcard payload from [`crate::wire`]. There is no JSON on
//! this path.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::AtomicU64;
use std::sync::atomic::Ordering;
use std::time::Duration;

use openraft::BasicNode;
use openraft::async_runtime::WatchReceiver;
use openraft::error::ClientWriteError;
use openraft::error::RaftError;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tonic::Request;
use tonic::Response;
use tonic::Status;
use tonic::metadata::MetadataValue;
use tonic::transport::Server;
use tonic::transport::server::TcpIncoming;

use matchengine_ledger_kit::api::api_addr_from_raft;
pub(crate) use matchengine_ledger_kit::api::forward_status;

use crate::LedgerRaft;
use crate::LedgerStateMachine;
use crate::network::grpc::MAX_MESSAGE_SIZE;
use crate::submit::SubmitBatcher;
use crate::types::AccountView;
use crate::types::LedgerCommand;
use crate::types::LedgerOutcome;
use crate::types::OrderId;
use crate::types::OrderView;
use crate::types::OutboxRecord;
use crate::wire;
use crate::wire::BufferPool;
use crate::wire::decode_command;
use crate::wire::decode_value;
use crate::wire::encode_response_pooled;
use crate::wire::encode_value_pooled;

pub mod pb {
    tonic::include_proto!("matchengine.ledger.v1");
}

use pb::AccountRequest;
use pb::AccountResponse;
use pb::AddLearnerRequest;
use pb::AdminReply;
use pb::AwaitPendingRequest;
use pb::ChangeMembershipRequest;
use pb::CursorRequest;
use pb::CursorResponse;
use pb::GridCandidatesRequest;
use pb::GridCandidatesResponse;
use pb::GridTransfersRequest;
use pb::GridTransfersResponse;
use pb::GridsRequest;
use pb::GridsResponse;
use pb::InitRequest;
use pb::ListOrdersRequest;
use pb::Member;
use pb::OrderRequest;
use pb::OrderResponse;
use pb::OrdersByIdRequest;
use pb::OrdersByIdResponse;
use pb::OrdersResponse;
use pb::OutboxClaimRequest;
use pb::OutboxRequest;
use pb::OutboxResponse;
use pb::PendingAmendsRequest;
use pb::PendingAmendsResponse;
use pb::ProjectionFeedRequest;
use pb::ProjectionFeedResponse;
use pb::ProjectionSnapshotRequest;
use pb::ProjectionSnapshotResponse;
use pb::SequenceRequest;
use pb::StateDigestRequest;
use pb::StateDigestResponse;
use pb::SubmitBatchRequest;
use pb::SubmitBatchResponse;
use pb::SubmitRequest;
use pb::SubmitResponse;
use pb::TargetStatusRequest;
use pb::TargetStatusResponse;
use pb::TransferLeaderRequest;
use pb::WaitOrdersRequest;
use pb::WaitOrdersResponse;
use pb::ledger_api_server::LedgerApi;
use pb::ledger_api_server::LedgerApiServer;

/// Hard cap on one `AwaitPending` wait. A dispatcher that waits longer simply
/// loops; a bounded server task is easier to reason about than one long-lived
/// waiter per replica.
pub(crate) const MAX_AWAIT_PENDING_MS: u64 = 5_000;

/// `AwaitPending` calls served.
pub(crate) static AWAIT_PENDING_WAITS: AtomicU64 = AtomicU64::new(0);
/// Calls that returned a claimable page.
pub(crate) static AWAIT_PENDING_READY: AtomicU64 = AtomicU64::new(0);
/// Calls that returned an empty page at the wait deadline.
pub(crate) static AWAIT_PENDING_TIMEOUTS: AtomicU64 = AtomicU64::new(0);
/// Applied-sequence wakeups observed while waiting.
pub(crate) static AWAIT_PENDING_WAKEUPS: AtomicU64 = AtomicU64::new(0);

/// Hard cap on one `WaitOrders` request (mirrors the batch read cap).
pub(crate) const MAX_WAIT_ORDERS: usize = 256;
/// Hard cap on one per-order wait in milliseconds.
pub(crate) const MAX_WAIT_ORDERS_MS: u64 = 5_000;
/// `WaitOrders` calls served.
pub(crate) static WAIT_ORDERS_WAITS: AtomicU64 = AtomicU64::new(0);
/// `WaitOrders` calls whose requested predicates all completed.
pub(crate) static WAIT_ORDERS_READY: AtomicU64 = AtomicU64::new(0);
/// `WaitOrders` calls that returned at least one deadline still pending.
pub(crate) static WAIT_ORDERS_TIMEOUTS: AtomicU64 = AtomicU64::new(0);
/// Applied-sequence wakeups observed while waiting for order predicates.
pub(crate) static WAIT_ORDERS_WAKEUPS: AtomicU64 = AtomicU64::new(0);

/// Half-open user-ID ranges owned by one ledger shard. An empty set keeps the
/// legacy single-shard behavior (every user is accepted).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct UserRangeSet {
    ranges: Vec<(u64, Option<u64>)>,
}

impl UserRangeSet {
    pub fn new(ranges: Vec<(u64, Option<u64>)>) -> Self {
        Self { ranges }
    }

    pub fn is_empty(&self) -> bool {
        self.ranges.is_empty()
    }

    /// Parses `from:to` where `to` is exclusive; an empty/`max` upper bound is
    /// unbounded (includes `u64::MAX`).
    pub fn parse(spec: &str) -> Result<(u64, Option<u64>), String> {
        let (from, to) = spec
            .split_once(':')
            .ok_or_else(|| format!("user range {spec:?} must be from:to"))?;
        let from = from
            .trim()
            .parse::<u64>()
            .map_err(|error| format!("invalid range start in {spec:?}: {error}"))?;
        let to = to.trim();
        let to = if to.is_empty() || to.eq_ignore_ascii_case("max") || to == "*" {
            None
        } else {
            Some(
                to.parse::<u64>()
                    .map_err(|error| format!("invalid range end in {spec:?}: {error}"))?,
            )
        };
        if to.is_some_and(|end| end <= from) {
            return Err(format!("user range {spec:?} is empty or reversed"));
        }
        Ok((from, to))
    }

    pub fn contains(&self, user: u64) -> bool {
        self.ranges.is_empty()
            || self
                .ranges
                .iter()
                .any(|(from, to)| user >= *from && to.is_none_or(|end| user < end))
    }

    fn check_user(&self, user: u64) -> Result<(), Status> {
        if self.contains(user) {
            Ok(())
        } else {
            Err(Status::failed_precondition(format!(
                "wrong_shard: user {user} is not owned by this ledger shard"
            )))
        }
    }

    fn check_command(&self, command: &LedgerCommand) -> Result<(), Status> {
        if self.is_empty() {
            return Ok(());
        }
        match command {
            LedgerCommand::PlaceIntent { user, .. }
            | LedgerCommand::PlaceIntentWithClientOrderId { user, .. }
            | LedgerCommand::Deposit { user, .. }
            | LedgerCommand::Withdraw { user, .. }
            | LedgerCommand::BridgeWithdraw { user, .. }
            | LedgerCommand::Reserve { user, .. }
            | LedgerCommand::CreateGrid { user, .. }
            | LedgerCommand::FenceGrid { user, .. }
            | LedgerCommand::ResumeGrid { user, .. }
            | LedgerCommand::ApplyGridObservation { user, .. }
            | LedgerCommand::TransferStrategyFund { user, .. } => self.check_user(*user),
            LedgerCommand::Transfer { from, to, .. } => {
                self.check_user(*from)?;
                self.check_user(*to)
            }
            LedgerCommand::Batch { commands } => {
                for command in commands {
                    self.check_command(command)?;
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }
}

#[derive(Clone)]
pub struct LedgerApiService {
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
    /// The uniform API port this cell serves. A follower's redirect carries the
    /// leader's Raft host with this API port, so clients can re-dial the leader.
    api_port: u16,
    /// Raft-port-minus-offset rule for the leader API port. `1` matches the
    /// Kubernetes layout (Raft 7101, API 7100); a same-host multi-port layout
    /// (Raft 7200/7201/7202, API 7100/7101/7102) sets `100`. `0` keeps the
    /// uniform `api_port` fallback.
    api_port_offset: u16,
    /// Coalesces concurrent writes into one Raft entry. It only runs on this
    /// node; a follower's batch fails with a leader redirect like any other
    /// `client_write`.
    batcher: SubmitBatcher,
    /// Reuses response postcard buffers across RPCs (returned when the
    /// zero-copy `Bytes` response is dropped).
    buffers: BufferPool,
    user_ranges: UserRangeSet,
}

impl LedgerApiService {
    pub fn new(
        raft: LedgerRaft,
        state_machine: LedgerStateMachine,
        api_port: u16,
        api_port_offset: u16,
        batcher: SubmitBatcher,
    ) -> Self {
        Self::with_user_ranges(
            raft,
            state_machine,
            api_port,
            api_port_offset,
            batcher,
            UserRangeSet::default(),
        )
    }

    pub fn with_user_ranges(
        raft: LedgerRaft,
        state_machine: LedgerStateMachine,
        api_port: u16,
        api_port_offset: u16,
        batcher: SubmitBatcher,
        user_ranges: UserRangeSet,
    ) -> Self {
        Self {
            raft,
            state_machine,
            api_port,
            api_port_offset,
            batcher,
            buffers: BufferPool::default(),
            user_ranges,
        }
    }

    async fn account(&self, user: u64, asset: u32) -> AccountView {
        self.state_machine.account_view(user, asset).await
    }

    /// Rejects a follower for a control-plane query that must observe the
    /// leader's current state (for example cancel/amend intent resolution).
    fn ensure_leader(&self) -> Result<(), Status> {
        let metrics = self.raft.metrics().borrow_watched().clone();
        if metrics.current_leader == Some(metrics.id) {
            Ok(())
        } else {
            Err(self.leader_redirect("not leader".to_string()))
        }
    }

    /// Waits briefly for a read member to apply through `min_seq`. A member
    /// that cannot catch up redirects to the leader (or reports unavailability
    /// when there is no leader), so the client can choose a fresher node.
    async fn ensure_read_seq(&self, min_seq: u64) -> Result<(), Status> {
        if min_seq == 0 {
            return Ok(());
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut changed = self.state_machine.subscribe_state();
        loop {
            let _ = changed.borrow_and_update();
            let seq = self.state_machine.ledger_seq().await;
            if seq >= min_seq {
                return Ok(());
            }
            if Instant::now() >= deadline {
                return Err(
                    self.leader_redirect(format!("ledger seq {seq} is below min_seq {min_seq}"))
                );
            }
            tokio::select! {
                _ = changed.changed() => {}
                _ = tokio::time::sleep_until(deadline) => {}
            }
        }
    }

    /// Builds a redirect for an admin call made on a follower. The leader is
    /// taken from the local Raft metrics; its Raft host is mapped to the cell's
    /// uniform API port.
    fn leader_redirect(&self, message: String) -> Status {
        let metrics = self.raft.metrics().borrow_watched().clone();
        if let Some(leader_id) = metrics.current_leader
            && leader_id != metrics.id
        {
            let mut status = Status::failed_precondition(message);
            if let Ok(value) = MetadataValue::try_from(leader_id.to_string()) {
                status.metadata_mut().insert("leader-id", value);
            }
            if let Some(node) = metrics.membership_config.membership().get_node(&leader_id) {
                let api_addr = api_addr_from_raft(&node.addr, self.api_port, self.api_port_offset);
                if let Ok(value) = MetadataValue::try_from(api_addr.as_str()) {
                    status.metadata_mut().insert("leader-addr", value);
                }
            }
            return status;
        }
        Status::unavailable(message)
    }
}

#[tonic::async_trait]
impl LedgerApi for LedgerApiService {
    async fn submit(
        &self,
        request: Request<SubmitRequest>,
    ) -> Result<Response<SubmitResponse>, Status> {
        let command = decode_command(request.get_ref().command.as_ref())
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        self.user_ranges.check_command(&command)?;

        let response = self.batcher.submit(command).await?;
        let buffer = encode_response_pooled(&response, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(SubmitResponse { response: buffer }))
    }

    async fn submit_batch(
        &self,
        request: Request<SubmitBatchRequest>,
    ) -> Result<Response<SubmitBatchResponse>, Status> {
        let raw = &request.get_ref().commands;
        if raw.is_empty() {
            return Err(Status::invalid_argument(
                "batch must contain at least one command",
            ));
        }
        if raw.len() > crate::submit::MAX_BATCH_COMMANDS {
            return Err(Status::invalid_argument(format!(
                "batch must contain at most {} commands",
                crate::submit::MAX_BATCH_COMMANDS
            )));
        }

        let expected = raw.len();
        let mut commands = Vec::with_capacity(expected);
        let mut weight = 0usize;
        for bytes in raw {
            let command = decode_command(bytes)
                .map_err(|error| Status::invalid_argument(error.to_string()))?;
            if matches!(command, LedgerCommand::Batch { .. }) {
                return Err(Status::invalid_argument(
                    "nested Batch commands are not accepted; send their commands directly",
                ));
            }
            self.user_ranges.check_command(&command)?;
            weight = weight.saturating_add(crate::submit::command_weight(&command));
            commands.push(command);
        }
        // One heavy command (a large event page) is still a valid batch of
        // one and is isolated by the writer's weight budget. Reject only a
        // multi-command batch that would pack several bulk pages together.
        if expected > 1 && weight > crate::submit::MAX_BATCH_WEIGHT {
            return Err(Status::invalid_argument(format!(
                "batch weight {weight} exceeds {}",
                crate::submit::MAX_BATCH_WEIGHT
            )));
        }

        // One command, so the writer cannot split the caller's batch across
        // entries; it may still share the entry with other queued work.
        let response = self
            .batcher
            .submit(LedgerCommand::Batch { commands })
            .await?;
        let mut batch = response.batch;
        if batch.len() != expected {
            return Err(Status::internal(format!(
                "ledger batch returned {} responses for {expected} commands",
                batch.len()
            )));
        }
        let mut responses = Vec::with_capacity(expected);
        for item in batch.drain(..) {
            let buffer = encode_response_pooled(&item, &self.buffers)
                .map_err(|error| Status::internal(error.to_string()))?;
            responses.push(buffer);
        }
        Ok(Response::new(SubmitBatchResponse {
            responses,
            seq: response.seq,
        }))
    }

    async fn get_account(
        &self,
        request: Request<AccountRequest>,
    ) -> Result<Response<AccountResponse>, Status> {
        let request = request.get_ref();
        self.ensure_read_seq(request.min_seq).await?;
        let view = self.account(request.user, request.asset).await;
        let buffer = encode_value_pooled(&view, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(AccountResponse { payload: buffer }))
    }

    async fn get_order(
        &self,
        request: Request<OrderRequest>,
    ) -> Result<Response<OrderResponse>, Status> {
        if request.get_ref().leader_only {
            self.ensure_leader()?;
        }
        self.ensure_read_seq(request.get_ref().min_seq).await?;
        let order_id: OrderId = decode_value(&request.get_ref().order_id)
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        let view = self.state_machine.order_view(order_id).await;
        let buffer = encode_value_pooled(&view, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(OrderResponse { payload: buffer }))
    }

    async fn get_orders(
        &self,
        request: Request<OrdersByIdRequest>,
    ) -> Result<Response<OrdersByIdResponse>, Status> {
        let request = request.get_ref();
        if request.leader_only {
            self.ensure_leader()?;
        }
        self.ensure_read_seq(request.min_seq).await?;
        if request.order_ids.is_empty() || request.order_ids.len() > 256 {
            return Err(Status::invalid_argument(
                "GetOrders needs 1..=256 order ids",
            ));
        }
        let mut ids = Vec::with_capacity(request.order_ids.len());
        for raw in &request.order_ids {
            ids.push(
                decode_value::<OrderId>(raw)
                    .map_err(|error| Status::invalid_argument(error.to_string()))?,
            );
        }
        let views = self.state_machine.orders_view(&ids).await;
        let seq = self.state_machine.seq().await;
        let buffer = encode_value_pooled(&views, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(OrdersByIdResponse {
            payload: buffer,
            seq,
        }))
    }

    async fn get_order_by_sequence(
        &self,
        request: Request<SequenceRequest>,
    ) -> Result<Response<OrderResponse>, Status> {
        let request = request.get_ref();
        if request.leader_only {
            self.ensure_leader()?;
        }
        self.ensure_read_seq(request.min_seq).await?;
        let order = self
            .state_machine
            .order_by_sequence(request.target, request.sequence)
            .await;
        let buffer = encode_value_pooled(&order, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(OrderResponse { payload: buffer }))
    }

    async fn list_orders(
        &self,
        request: Request<ListOrdersRequest>,
    ) -> Result<Response<OrdersResponse>, Status> {
        let request = request.get_ref();
        self.ensure_read_seq(request.min_seq).await?;
        let limit = if request.limit == 0 {
            100_000
        } else {
            (request.limit as usize).clamp(1, 100_000)
        };
        let orders = self
            .state_machine
            .reconcile_orders(request.target, request.include_terminal, limit)
            .await;
        let seq = self.state_machine.seq().await;
        let buffer = encode_value_pooled(&orders, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(OrdersResponse {
            payload: buffer,
            seq,
        }))
    }

    async fn get_cursor(
        &self,
        request: Request<CursorRequest>,
    ) -> Result<Response<CursorResponse>, Status> {
        let request = request.get_ref();
        self.ensure_read_seq(request.min_seq).await?;
        let cursor = self
            .state_machine
            .engine_cursor(request.target, request.engine)
            .await;
        let buffer = encode_value_pooled(&cursor, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(CursorResponse { payload: buffer }))
    }

    async fn get_target_status(
        &self,
        request: Request<TargetStatusRequest>,
    ) -> Result<Response<TargetStatusResponse>, Status> {
        let request = request.get_ref();
        self.ensure_read_seq(request.min_seq).await?;
        let status = self.state_machine.target_status(request.target).await;
        let buffer = encode_value_pooled(&status, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        let seq = self.state_machine.seq().await;
        Ok(Response::new(TargetStatusResponse {
            payload: buffer,
            seq,
        }))
    }

    async fn get_state_digest(
        &self,
        request: Request<StateDigestRequest>,
    ) -> Result<Response<StateDigestResponse>, Status> {
        let request = request.get_ref();
        if request.leader_only {
            self.ensure_leader()?;
        }
        self.ensure_read_seq(request.min_seq).await?;
        let digest = self.state_machine.state_digest().await;
        let buffer = encode_value_pooled(&digest, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(StateDigestResponse { payload: buffer }))
    }

    async fn projection_feed(
        &self,
        request: Request<ProjectionFeedRequest>,
    ) -> Result<Response<ProjectionFeedResponse>, Status> {
        let request = request.get_ref();
        let limit = if request.limit == 0 {
            512
        } else {
            (request.limit as usize).clamp(1, 4096)
        };
        let page = self
            .state_machine
            .projection_feed_tail(request.after_seq, limit)
            .await;
        let buffer = encode_value_pooled(&page, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(ProjectionFeedResponse { payload: buffer }))
    }

    async fn projection_snapshot(
        &self,
        request: Request<ProjectionSnapshotRequest>,
    ) -> Result<Response<ProjectionSnapshotResponse>, Status> {
        let request = request.get_ref();
        let max_bytes = if request.max_bytes == 0 {
            4 * 1024 * 1024
        } else {
            request.max_bytes as usize
        };
        let chunk = self
            .state_machine
            .projection_snapshot_chunk(request.snapshot_seq, request.offset, max_bytes)
            .await
            .map_err(Status::internal)?;
        let buffer = encode_value_pooled(&chunk, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(ProjectionSnapshotResponse {
            payload: buffer,
        }))
    }

    async fn pending_outbox(
        &self,
        request: Request<OutboxRequest>,
    ) -> Result<Response<OutboxResponse>, Status> {
        let request = request.get_ref();
        self.ensure_read_seq(request.min_seq).await?;
        let limit = request.limit.clamp(1, 4096) as usize;
        let records = self.state_machine.pending_outbox(limit).await;
        let seq = self.state_machine.seq().await;
        let buffer = encode_value_pooled(&records, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(OutboxResponse {
            payload: buffer,
            seq,
        }))
    }

    async fn await_pending(
        &self,
        request: Request<AwaitPendingRequest>,
    ) -> Result<Response<OutboxResponse>, Status> {
        let request = request.get_ref();
        self.ensure_read_seq(request.min_seq).await?;
        let worker = request.worker;
        let now_ms = request.now_ms;
        let limit = request.limit.clamp(1, 4096) as usize;
        let wait_ms = request.wait_ms.min(MAX_AWAIT_PENDING_MS);
        let deadline = Instant::now() + Duration::from_millis(wait_ms);

        // Subscribe before reading. `borrow_and_update` marks the current
        // sequence seen, so an apply between the read and the wait cannot be
        // lost. The linearizable barrier (when requested) was taken above;
        // wakeups only read locally applied state.
        let mut changed = self.state_machine.subscribe_state();
        AWAIT_PENDING_WAITS.fetch_add(1, Ordering::Relaxed);
        loop {
            let _ = changed.borrow_and_update();
            let (records, seq) = self
                .state_machine
                .claimable_outbox_page(worker, now_ms, limit, &request.targets)
                .await;
            if !records.is_empty() || wait_ms == 0 || Instant::now() >= deadline {
                if records.is_empty() {
                    AWAIT_PENDING_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
                } else {
                    AWAIT_PENDING_READY.fetch_add(1, Ordering::Relaxed);
                }
                let buffer = encode_value_pooled(&records, &self.buffers)
                    .map_err(|error| Status::internal(error.to_string()))?;
                return Ok(Response::new(OutboxResponse {
                    payload: buffer,
                    seq,
                }));
            }
            if changed.has_changed().unwrap_or(false) {
                continue;
            }
            tokio::select! {
                _ = changed.changed() => {
                    AWAIT_PENDING_WAKEUPS.fetch_add(1, Ordering::Relaxed);
                }
                _ = tokio::time::sleep_until(deadline) => {}
            }
        }
    }

    async fn wait_orders(
        &self,
        request: Request<WaitOrdersRequest>,
    ) -> Result<Response<WaitOrdersResponse>, Status> {
        let request = request.get_ref();
        let waits: Vec<crate::types::WaitOrder> =
            decode_value(&request.payload).map_err(|error| {
                Status::invalid_argument(format!("invalid WaitOrders payload: {error}"))
            })?;
        if waits.is_empty() || waits.len() > MAX_WAIT_ORDERS {
            return Err(Status::invalid_argument(format!(
                "WaitOrders needs 1..={MAX_WAIT_ORDERS} order waits"
            )));
        }
        let started = Instant::now();
        let deadlines: Vec<Instant> = waits
            .iter()
            .map(|wait| started + Duration::from_millis(wait.wait_ms.min(MAX_WAIT_ORDERS_MS)))
            .collect();
        let max_deadline = deadlines.iter().copied().max().unwrap_or(started);

        // Subscribe before the first probe so an apply between the probe and
        // the wait cannot be lost. `borrow_and_update` marks the current
        // applied sequence seen before evaluating state; a wakeup then only
        // re-reads locally applied state.
        let mut changed = self.state_machine.subscribe_state();
        WAIT_ORDERS_WAITS.fetch_add(1, Ordering::Relaxed);
        let mut last: Vec<Option<OrderView>> = vec![None; waits.len()];
        let mut finalized = vec![false; waits.len()];
        let mut timed_out = false;

        loop {
            let _ = changed.borrow_and_update();
            let (probe, mut seq) = self.state_machine.wait_orders_probe_with_seq(&waits).await;
            if request.min_seq > 0 && seq < request.min_seq {
                if Instant::now() >= max_deadline {
                    return Err(self.leader_redirect(format!(
                        "ledger seq {seq} is below min_seq {}",
                        request.min_seq
                    )));
                }
                if changed.has_changed().unwrap_or(false) {
                    continue;
                }
                tokio::select! {
                    _ = changed.changed() => {
                        WAIT_ORDERS_WAKEUPS.fetch_add(1, Ordering::Relaxed);
                    }
                    _ = tokio::time::sleep_until(max_deadline) => {}
                }
                continue;
            }

            let now = Instant::now();
            let mut expired = Vec::new();
            let mut next_deadline: Option<Instant> = None;
            for (index, _wait) in waits.iter().enumerate() {
                if finalized[index] {
                    continue;
                }
                if let Some(view) = &probe[index] {
                    last[index] = Some(view.clone());
                    finalized[index] = true;
                    continue;
                }
                if now >= deadlines[index] {
                    finalized[index] = true;
                    timed_out = true;
                    expired.push(index);
                } else {
                    next_deadline = Some(match next_deadline {
                        Some(current) => current.min(deadlines[index]),
                        None => deadlines[index],
                    });
                }
            }
            if !expired.is_empty() {
                let ids: Vec<OrderId> =
                    expired.iter().map(|index| waits[*index].order_id).collect();
                let (views, current_seq) = self.state_machine.orders_view_with_seq(&ids).await;
                for (index, view) in expired.into_iter().zip(views) {
                    if view.is_some() {
                        last[index] = view;
                    }
                }
                seq = current_seq;
            }
            if finalized.iter().all(|done| *done) {
                if timed_out {
                    WAIT_ORDERS_TIMEOUTS.fetch_add(1, Ordering::Relaxed);
                } else {
                    WAIT_ORDERS_READY.fetch_add(1, Ordering::Relaxed);
                }
                let buffer = encode_value_pooled(&last, &self.buffers)
                    .map_err(|error| Status::internal(error.to_string()))?;
                return Ok(Response::new(WaitOrdersResponse {
                    payload: buffer,
                    seq,
                }));
            }
            let wake = next_deadline.expect("unsettled wait has a future deadline");
            if changed.has_changed().unwrap_or(false) {
                continue;
            }
            tokio::select! {
                _ = changed.changed() => {
                    WAIT_ORDERS_WAKEUPS.fetch_add(1, Ordering::Relaxed);
                }
                _ = tokio::time::sleep_until(wake) => {}
            }
        }
    }

    async fn pending_amends(
        &self,
        request: Request<PendingAmendsRequest>,
    ) -> Result<Response<PendingAmendsResponse>, Status> {
        let request = request.get_ref();
        self.ensure_read_seq(request.min_seq).await?;
        let limit = request.limit.clamp(1, 4096) as usize;
        let (views, seq) = self.state_machine.pending_amends_with_seq(limit).await;
        let buffer = encode_value_pooled(&views, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(PendingAmendsResponse {
            payload: buffer,
            seq,
        }))
    }

    async fn list_grids(
        &self,
        request: Request<GridsRequest>,
    ) -> Result<Response<GridsResponse>, Status> {
        let request = request.get_ref();
        self.ensure_read_seq(request.min_seq).await?;
        let (view, seq) = self.state_machine.grid_list_with_seq(request.user).await;
        let buffer = encode_value_pooled(&view, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(GridsResponse {
            payload: buffer,
            seq,
        }))
    }

    async fn grid_decision_candidates(
        &self,
        request: Request<GridCandidatesRequest>,
    ) -> Result<Response<GridCandidatesResponse>, Status> {
        let request = request.get_ref();
        self.ensure_read_seq(request.min_seq).await?;
        let limit = request.limit.clamp(1, 4096) as usize;
        let (page, seq) = self
            .state_machine
            .grid_candidates_with_seq(request.target, request.after_strategy_id, limit)
            .await;
        let buffer = encode_value_pooled(&page, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(GridCandidatesResponse {
            payload: buffer,
            seq,
        }))
    }

    async fn list_grid_transfers(
        &self,
        request: Request<GridTransfersRequest>,
    ) -> Result<Response<GridTransfersResponse>, Status> {
        let request = request.get_ref();
        self.ensure_read_seq(request.min_seq).await?;
        let (rows, seq) = self
            .state_machine
            .grid_transfers_with_seq(request.user, request.strategy_id)
            .await;
        let buffer = encode_value_pooled(&rows, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(GridTransfersResponse {
            payload: buffer,
            seq,
        }))
    }

    async fn claim_outbox(
        &self,
        request: Request<OutboxClaimRequest>,
    ) -> Result<Response<OutboxResponse>, Status> {
        let metrics = self.raft.metrics().borrow_watched().clone();
        if metrics.current_leader != Some(metrics.id) {
            return Err(self.leader_redirect("not leader".to_string()));
        }
        let request = request.get_ref();
        let limit = request.limit.clamp(1, 4096);
        let lease_ms = request.lease_ms.clamp(1, 300_000);
        let response = self
            .raft
            .client_write(LedgerCommand::ClaimOutbox {
                worker: request.worker,
                now_ms: request.now_ms,
                lease_ms,
                limit,
                targets: request.targets.clone(),
            })
            .await
            .map_err(|error| map_client_write_error(error, self.api_port, self.api_port_offset))?
            .data;
        if !matches!(response.outcome, LedgerOutcome::OutboxClaimed) {
            return Err(Status::internal(format!(
                "unexpected claim response: {:?}",
                response.outcome
            )));
        }
        let buffer = encode_value_pooled(&response.records, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(OutboxResponse {
            payload: buffer,
            seq: response.seq,
        }))
    }

    async fn init(&self, request: Request<InitRequest>) -> Result<Response<AdminReply>, Status> {
        if self
            .raft
            .is_initialized()
            .await
            .map_err(|error| Status::internal(error.to_string()))?
        {
            return Err(Status::already_exists(
                "ledger cluster is already initialized",
            ));
        }
        let members: BTreeMap<u64, BasicNode> = request
            .into_inner()
            .members
            .into_iter()
            .map(|Member { id, addr }| (id, BasicNode::new(addr)))
            .collect();
        if members.is_empty() {
            return Err(Status::invalid_argument(
                "init requires at least one member",
            ));
        }
        self.raft
            .initialize(members)
            .await
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(AdminReply {}))
    }

    async fn add_learner(
        &self,
        request: Request<AddLearnerRequest>,
    ) -> Result<Response<AdminReply>, Status> {
        let request = request.into_inner();
        self.raft
            .add_learner(request.id, BasicNode::new(request.addr), request.blocking)
            .await
            .map_err(|error| map_client_write_error(error, self.api_port, self.api_port_offset))?;
        Ok(Response::new(AdminReply {}))
    }

    async fn change_membership(
        &self,
        request: Request<ChangeMembershipRequest>,
    ) -> Result<Response<AdminReply>, Status> {
        let request = request.into_inner();
        let voters: BTreeSet<u64> = request.voters.into_iter().collect();
        if voters.is_empty() {
            return Err(Status::invalid_argument(
                "change_membership requires at least one voter",
            ));
        }
        self.raft
            .change_membership(voters, request.retain)
            .await
            .map_err(|error| map_client_write_error(error, self.api_port, self.api_port_offset))?;
        Ok(Response::new(AdminReply {}))
    }

    async fn transfer_leader(
        &self,
        request: Request<TransferLeaderRequest>,
    ) -> Result<Response<AdminReply>, Status> {
        let target = request.into_inner().id;
        match self.raft.trigger().transfer_leader(target).await {
            Ok(()) => Ok(Response::new(AdminReply {})),
            Err(error) => Err(self.leader_redirect(error.to_string())),
        }
    }
}

pub(crate) fn map_client_write_error(
    error: RaftError<crate::LedgerTypeConfig, ClientWriteError<crate::LedgerTypeConfig>>,
    api_port: u16,
    api_port_offset: u16,
) -> Status {
    match error {
        RaftError::APIError(
            ClientWriteError::ForwardToLeader(forward)
            | ClientWriteError::LogEntryDiscarded(forward),
        ) => forward_status(forward, api_port, api_port_offset),
        RaftError::APIError(other) => Status::internal(other.to_string()),
        RaftError::Fatal(fatal) => Status::unavailable(fatal.to_string()),
    }
}

/// A running API server and its shutdown handle.
pub struct ApiHandle {
    pub addr: SocketAddr,
    shutdown: oneshot::Sender<()>,
    join: JoinHandle<io::Result<()>>,
}

impl ApiHandle {
    pub async fn shutdown(self) {
        let _ = self.shutdown.send(());
        let _ = self.join.await;
    }
}

/// Binds an ephemeral API port and serves `LedgerApi`.
pub async fn spawn(raft: LedgerRaft, state_machine: LedgerStateMachine) -> io::Result<ApiHandle> {
    spawn_at(
        raft,
        state_machine,
        SocketAddr::from(([127, 0, 0, 1], 0)),
        1,
    )
    .await
}

/// Serves `LedgerApi` on a specific address.
pub async fn spawn_at(
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
    addr: SocketAddr,
    api_port_offset: u16,
) -> io::Result<ApiHandle> {
    spawn_at_with_user_ranges(
        raft,
        state_machine,
        addr,
        api_port_offset,
        UserRangeSet::default(),
    )
    .await
}

/// Serves `LedgerApi` with a configured user-ID ownership filter.
pub async fn spawn_at_with_user_ranges(
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
    addr: SocketAddr,
    api_port_offset: u16,
    user_ranges: UserRangeSet,
) -> io::Result<ApiHandle> {
    let listener = TcpListener::bind(addr).await?;
    let addr = listener.local_addr()?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let batcher = SubmitBatcher::spawn(raft.clone(), addr.port(), api_port_offset);
    let service = LedgerApiService::with_user_ranges(
        raft,
        state_machine,
        addr.port(),
        api_port_offset,
        batcher,
        user_ranges,
    );

    let join = tokio::spawn(async move {
        Server::builder()
            // Busy BFF/console clients cancel requests while a periodic snapshot
            // briefly holds the state lock. The h2 default of 20 pending
            // remotely-reset streams turns that burst into a connection-level
            // ENHANCE_YOUR_CALM GOAWAY that kills every unaffected in-flight
            // RPC on the same connection. Keep a bounded cap, with headroom for
            // legitimate cancellations.
            .http2_max_pending_accept_reset_streams(Some(256))
            .add_service(
                // Projection feed pages and snapshots exceed tonic's 4 MiB default.
                LedgerApiServer::new(service)
                    .max_decoding_message_size(MAX_MESSAGE_SIZE)
                    .max_encoding_message_size(MAX_MESSAGE_SIZE),
            )
            .serve_with_incoming_shutdown(
                TcpIncoming::from(listener).with_nodelay(Some(true)),
                async {
                    let _ = shutdown_rx.await;
                },
            )
            .await
            .map_err(|error| io::Error::other(error.to_string()))
    });

    Ok(ApiHandle {
        addr,
        shutdown: shutdown_tx,
        join,
    })
}

/// Decodes an `AccountResponse` payload (used by the test/client helpers).
pub fn decode_account(bytes: &[u8]) -> Result<AccountView, wire::WireError> {
    decode_value(bytes)
}

/// Decodes a `GetOrder` payload.
pub fn decode_order(bytes: &[u8]) -> Result<Option<OrderView>, wire::WireError> {
    decode_value(bytes)
}

/// Decodes a `PendingOutbox` payload.
pub fn decode_outbox(bytes: &[u8]) -> Result<Vec<OutboxRecord>, wire::WireError> {
    decode_value(bytes)
}

/// Decodes a `GetCursor` payload.
pub fn decode_cursor(
    bytes: &[u8],
) -> Result<Option<matchengine_raft::match_result::EventId>, wire::WireError> {
    decode_value(bytes)
}

#[cfg(test)]
mod tests {
    use super::UserRangeSet;
    use super::api_addr_from_raft;
    use crate::types::LedgerCommand;
    use matchengine_raft::order_book::Fixed;

    #[test]
    fn user_ranges_accept_owned_users_and_reject_wrong_shard_writes() {
        let ranges = UserRangeSet::new(vec![
            UserRangeSet::parse("0:1000").unwrap(),
            UserRangeSet::parse("4294967295:4294967296").unwrap(),
            UserRangeSet::parse("18446744073709551615:").unwrap(),
        ]);
        assert!(ranges.contains(0));
        assert!(ranges.contains(999));
        assert!(!ranges.contains(1000));
        assert!(ranges.contains(4_294_967_295));
        assert!(ranges.contains(u64::MAX));
        let allowed = LedgerCommand::Deposit {
            user: 999,
            asset: 1,
            amount: Fixed::from_units(1),
            external_ref: 1,
        };
        assert!(ranges.check_command(&allowed).is_ok());
        let rejected = LedgerCommand::Deposit {
            user: 1000,
            asset: 1,
            amount: Fixed::from_units(1),
            external_ref: 2,
        };
        assert!(ranges.check_command(&rejected).is_err());
        assert!(
            ranges
                .check_command(&LedgerCommand::BridgeWithdraw {
                    user: 1000,
                    asset: 1,
                    amount: Fixed::from_units(1),
                    external_ref: 3,
                })
                .is_err()
        );
        let transfer = LedgerCommand::Transfer {
            from: 1,
            to: 1000,
            asset: 1,
            amount: Fixed::from_units(1),
        };
        assert!(ranges.check_command(&transfer).is_err());
        assert!(UserRangeSet::parse("10:10").is_err());
        assert!(UserRangeSet::parse("1000:1000").is_err());
    }

    #[test]
    fn redirect_uses_the_raft_port_offset() {
        assert_eq!(
            "ledger-ha-1.ledger-ha-headless.match-eu-1.svc.cluster.local:7100",
            api_addr_from_raft(
                "ledger-ha-1.ledger-ha-headless.match-eu-1.svc.cluster.local:7101",
                7100,
                1
            )
        );
        // Same-host bare metal: Raft 7200/7201/7202, API 7100/7101/7102.
        assert_eq!(
            "127.0.0.1:7100",
            api_addr_from_raft("127.0.0.1:7200", 7100, 100)
        );
        assert_eq!(
            "127.0.0.1:7101",
            api_addr_from_raft("127.0.0.1:7201", 7101, 100)
        );
        // Offset 0 keeps the old uniform-API-port behaviour.
        assert_eq!(
            "127.0.0.1:7100",
            api_addr_from_raft("127.0.0.1:7201", 7100, 0)
        );
        assert_eq!("no-port", api_addr_from_raft("no-port", 7100, 1));
    }
}
