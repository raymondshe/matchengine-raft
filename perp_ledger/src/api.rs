//! Internal gRPC ledger API.
//!
//! The protobuf envelope carries a `bytes` field; the command/response body is
//! the versioned postcard payload from [`crate::wire`]. There is no JSON on
//! this path.

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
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
use crate::read_budget::ReadBudget;
use crate::read_budget::ReadPermit;
use crate::read_budget::page_cost;
use crate::read_budget::read_key_cost;
use crate::read_budget::user_state_cost;
use crate::submit::SubmitBatcher;
use crate::types::AccountView;
use crate::types::BindingPageView;
use crate::types::BridgeTransferView;
use crate::types::LedgerCommand;
use crate::types::OrderId;
use crate::types::OrderView;
use crate::types::OutboxRecord;
use crate::types::OutboxRecordView;
use crate::types::RouterBindingView;
use crate::types::TargetId;
use crate::wire;
use crate::wire::BufferPool;
use crate::wire::decode_command;
use crate::wire::decode_value;
use crate::wire::encode_response_pooled;
use crate::wire::encode_value_pooled;

pub mod pb {
    tonic::include_proto!("matchengine.perp.v1");
}

use pb::AccountRequest;
use pb::AccountResponse;
use pb::AddLearnerRequest;
use pb::AdminReply;
use pb::AwaitPendingRequest;
use pb::ChangeMembershipRequest;
use pb::CursorRequest;
use pb::CursorResponse;
use pb::InitRequest;
use pb::Member;
use pb::OrderRequest;
use pb::OrderResponse;
use pb::OrdersRequest;
use pb::OrdersResponse;
use pb::OutboxClaimRequest;
use pb::OutboxRequest;
use pb::OutboxResponse;
use pb::ProjectionFeedRequest;
use pb::ProjectionFeedResponse;
use pb::ProjectionSnapshotRequest;
use pb::ProjectionSnapshotResponse;
use pb::ReadRequest;
use pb::ReadResponse;
use pb::SequenceRequest;
use pb::SubmitBatchRequest;
use pb::SubmitBatchResponse;
use pb::SubmitRequest;
use pb::SubmitResponse;
use pb::TransferLeaderRequest;
use pb::UserStateRequest;
use pb::UserStateResponse;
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

/// Hard cap on one `WaitOrders` request.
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

/// Half-open user-ID ranges owned by one perp shard. Empty keeps the legacy
/// single-shard behavior (every user accepted).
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

    /// Parses `from:to` (exclusive end; empty/`max` means unbounded).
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
                "wrong_shard: user {user} is not owned by this perp ledger shard"
            )))
        }
    }

    fn check_command(&self, command: &LedgerCommand) -> Result<(), Status> {
        if self.is_empty() {
            return Ok(());
        }
        match command {
            LedgerCommand::CreditCollateral { user, .. }
            | LedgerCommand::DebitCollateral { user, .. }
            | LedgerCommand::PlacePerpIntent { user, .. }
            | LedgerCommand::PlacePerpIntentWithClientOrderId { user, .. }
            | LedgerCommand::PlacePerpConditional { user, .. }
            | LedgerCommand::BeginBridgeTransfer { user, .. }
            | LedgerCommand::StartLiquidation { user, .. }
            | LedgerCommand::StartLiquidationAuction { user, .. } => self.check_user(*user),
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
    /// Kubernetes layout (Raft 7201, API 7200); a same-host multi-port layout
    /// sets the cell's offset. `0` keeps the uniform API-port fallback.
    api_port_offset: u16,
    /// Coalesces concurrent writes into one Raft entry. It only runs on this
    /// node; a follower's batch fails with a leader redirect like any other
    /// `client_write`.
    batcher: SubmitBatcher,
    /// Per-cell read admission and weighted query budget. Every read RPC holds
    /// one permit for the bounded work it requests; over-budget reads return
    /// `RESOURCE_EXHAUSTED` with a retry hint instead of piling up behind the
    /// state lock.
    read_budget: Arc<ReadBudget>,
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
        Self::with_read_budget(
            raft,
            state_machine,
            api_port,
            api_port_offset,
            batcher,
            Arc::new(ReadBudget::default()),
        )
    }

    pub fn with_read_budget(
        raft: LedgerRaft,
        state_machine: LedgerStateMachine,
        api_port: u16,
        api_port_offset: u16,
        batcher: SubmitBatcher,
        read_budget: Arc<ReadBudget>,
    ) -> Self {
        Self::with_read_budget_and_user_ranges(
            raft,
            state_machine,
            api_port,
            api_port_offset,
            batcher,
            read_budget,
            UserRangeSet::default(),
        )
    }

    pub fn with_read_budget_and_user_ranges(
        raft: LedgerRaft,
        state_machine: LedgerStateMachine,
        api_port: u16,
        api_port_offset: u16,
        batcher: SubmitBatcher,
        read_budget: Arc<ReadBudget>,
        user_ranges: UserRangeSet,
    ) -> Self {
        Self {
            raft,
            state_machine,
            api_port,
            api_port_offset,
            batcher,
            read_budget,
            buffers: BufferPool::default(),
            user_ranges,
        }
    }

    async fn account(&self, user: u64, asset: u32) -> AccountView {
        self.state_machine.account_view(user, asset).await
    }

    /// Reserves read-budget capacity for one RPC. `ResourceExhausted` is the
    /// same edge signal the matching engine uses for write admission.
    fn admit_read(&self, units: usize) -> Result<ReadPermit, Status> {
        self.read_budget.try_acquire(units).map_err(|rejected| {
            let mut status = Status::resource_exhausted(rejected.message());
            if let Ok(value) = MetadataValue::try_from(rejected.retry_after_ms().to_string()) {
                status.metadata_mut().insert("retry-after-ms", value);
            }
            status
        })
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
            let seq = self.state_machine.seq().await;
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
        let _permit = self.admit_read(1)?;
        self.ensure_read_seq(request.min_seq).await?;
        let view = self.account(request.user, request.asset).await;
        let buffer = encode_value_pooled(&view, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(AccountResponse { payload: buffer }))
    }

    async fn get_user_state(
        &self,
        request: Request<UserStateRequest>,
    ) -> Result<Response<UserStateResponse>, Status> {
        let request = request.get_ref();
        let conditional_limit = usize::try_from(request.conditional_limit)
            .unwrap_or(0)
            .clamp(1, 256);
        let transfer_limit = usize::try_from(request.transfer_limit)
            .unwrap_or(0)
            .clamp(1, 4096);
        let _permit = self.admit_read(user_state_cost(conditional_limit, transfer_limit))?;
        if request.leader_only {
            self.ensure_leader()?;
        }
        self.ensure_read_seq(request.min_seq).await?;
        let view = self
            .state_machine
            .user_state_view(
                request.user,
                request.asset,
                request.instrument,
                conditional_limit,
                transfer_limit,
            )
            .await;
        let seq = view.seq;
        let buffer = encode_value_pooled(&view, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(UserStateResponse {
            payload: buffer,
            seq,
        }))
    }

    async fn get_order(
        &self,
        request: Request<OrderRequest>,
    ) -> Result<Response<OrderResponse>, Status> {
        let _permit = self.admit_read(1)?;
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
        request: Request<OrdersRequest>,
    ) -> Result<Response<OrdersResponse>, Status> {
        let request = request.get_ref();
        let _permit = self.admit_read(1)?;
        if request.leader_only {
            self.ensure_leader()?;
        }
        self.ensure_read_seq(request.min_seq).await?;
        let order_ids: Vec<OrderId> = decode_value(&request.order_ids)
            .map_err(|error| Status::invalid_argument(error.to_string()))?;
        if order_ids.len() > 4096 {
            return Err(Status::invalid_argument("too many order ids"));
        }
        let views = self.state_machine.order_views(&order_ids).await;
        let buffer = encode_value_pooled(&views, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(OrdersResponse { payload: buffer }))
    }

    async fn get_order_by_sequence(
        &self,
        request: Request<SequenceRequest>,
    ) -> Result<Response<OrderResponse>, Status> {
        let request = request.get_ref();
        let _permit = self.admit_read(1)?;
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

    async fn get_cursor(
        &self,
        request: Request<CursorRequest>,
    ) -> Result<Response<CursorResponse>, Status> {
        let request = request.get_ref();
        let _permit = self.admit_read(1)?;
        self.ensure_read_seq(request.min_seq).await?;
        let cursor = self
            .state_machine
            .engine_cursor(request.target, request.engine)
            .await;
        let buffer = encode_value_pooled(&cursor, &self.buffers)
            .map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(CursorResponse { payload: buffer }))
    }

    async fn read(&self, request: Request<ReadRequest>) -> Result<Response<ReadResponse>, Status> {
        let request = request.get_ref();
        let _permit = self.admit_read(read_key_cost(&request.key))?;
        self.ensure_read_seq(request.min_seq).await?;
        let parts: Vec<&str> = request.key.split(':').collect();
        let value = match parts.as_slice() {
            ["cluster"] => {
                let metrics = self.raft.metrics().borrow_watched().clone();
                let membership = metrics.membership_config.membership();
                let voters: BTreeSet<_> = membership.voter_ids().collect();
                let nodes: Vec<_> = membership
                    .nodes()
                    .map(|(id, node)| {
                        serde_json::json!({
                            "id": id,
                            "addr": node.addr,
                            "voter": voters.contains(id),
                        })
                    })
                    .collect();
                serde_json::json!({
                    "node": metrics.id,
                    "leader": metrics.current_leader,
                    "voters": voters,
                    "nodes": nodes,
                })
            }
            ["stats"] => serde_json::json!(self.state_machine.stats().await),
            ["state_hash"] | ["state_digest"] => {
                serde_json::json!(self.state_machine.state_digest().await)
            }
            ["instrument", id] => {
                let id = id
                    .parse::<u32>()
                    .map_err(|_| Status::invalid_argument("invalid instrument"))?;
                serde_json::json!(self.state_machine.instrument_view(id).await)
            }
            ["position", user, instrument] => {
                let user = user
                    .parse::<u64>()
                    .map_err(|_| Status::invalid_argument("invalid user"))?;
                let instrument = instrument
                    .parse::<u32>()
                    .map_err(|_| Status::invalid_argument("invalid instrument"))?;
                serde_json::json!(self.state_machine.position_view(user, instrument).await)
            }
            ["positions", user] => {
                let user = user
                    .parse::<u64>()
                    .map_err(|_| Status::invalid_argument("invalid user"))?;
                serde_json::json!(self.state_machine.positions_view(user).await)
            }
            ["account", user, asset] => {
                let user = user
                    .parse::<u64>()
                    .map_err(|_| Status::invalid_argument("invalid user"))?;
                let asset = asset
                    .parse::<u32>()
                    .map_err(|_| Status::invalid_argument("invalid asset"))?;
                serde_json::json!(self.state_machine.account_view(user, asset).await)
            }
            ["hold", hold_id] => {
                let hold_id = hold_id
                    .parse::<crate::types::HoldId>()
                    .map_err(|_| Status::invalid_argument("invalid hold id"))?;
                serde_json::json!(self.state_machine.hold_remaining(hold_id).await)
            }
            ["mark", instrument] => {
                let instrument = instrument
                    .parse::<u32>()
                    .map_err(|_| Status::invalid_argument("invalid instrument"))?;
                serde_json::json!(self.state_machine.mark_view(instrument).await)
            }
            ["funding", instrument] => {
                let instrument = instrument
                    .parse::<u32>()
                    .map_err(|_| Status::invalid_argument("invalid instrument"))?;
                serde_json::json!(self.state_machine.funding_view(instrument).await)
            }
            ["funding_sweep", instrument, epoch] => {
                let instrument = instrument
                    .parse::<u32>()
                    .map_err(|_| Status::invalid_argument("invalid instrument"))?;
                let epoch = epoch
                    .parse::<u64>()
                    .map_err(|_| Status::invalid_argument("invalid epoch"))?;
                serde_json::json!(
                    self.state_machine
                        .funding_sweep_view(instrument, epoch)
                        .await
                )
            }
            ["insurance", pool] => {
                let pool = pool
                    .parse::<u32>()
                    .map_err(|_| Status::invalid_argument("invalid pool"))?;
                serde_json::json!(self.state_machine.insurance_view(pool).await)
            }
            ["instrument_risk", instrument] => {
                let instrument = instrument
                    .parse::<u32>()
                    .map_err(|_| Status::invalid_argument("invalid instrument"))?;
                serde_json::json!(self.state_machine.instrument_risk(instrument).await)
            }
            ["risk", user, instrument] => {
                let user = user
                    .parse::<u64>()
                    .map_err(|_| Status::invalid_argument("invalid user"))?;
                let instrument = instrument
                    .parse::<u32>()
                    .map_err(|_| Status::invalid_argument("invalid instrument"))?;
                serde_json::json!(
                    self.state_machine
                        .position_risk(user, instrument, matchengine_raft::order_book::Fixed::ZERO)
                        .await
                )
            }
            ["risk", user, instrument, mark] => {
                let user = user
                    .parse::<u64>()
                    .map_err(|_| Status::invalid_argument("invalid user"))?;
                let instrument = instrument
                    .parse::<u32>()
                    .map_err(|_| Status::invalid_argument("invalid instrument"))?;
                let mark = mark
                    .parse::<matchengine_raft::order_book::Fixed>()
                    .map_err(|_| Status::invalid_argument("invalid mark"))?;
                serde_json::json!(
                    self.state_machine
                        .position_risk(user, instrument, mark)
                        .await
                )
            }
            ["liquidations", instrument, mark, limit] => {
                let instrument = instrument
                    .parse::<u32>()
                    .map_err(|_| Status::invalid_argument("invalid instrument"))?;
                let mark = mark
                    .parse::<matchengine_raft::order_book::Fixed>()
                    .map_err(|_| Status::invalid_argument("invalid mark"))?;
                let limit = limit
                    .parse::<usize>()
                    .map_err(|_| Status::invalid_argument("invalid limit"))?
                    .clamp(1, 4096);
                serde_json::json!(
                    self.state_machine
                        .liquidation_candidates(instrument, mark, limit)
                        .await
                )
            }
            ["risk_orders", instrument, limit] => {
                let instrument = instrument
                    .parse::<u32>()
                    .map_err(|_| Status::invalid_argument("invalid instrument"))?;
                let limit = limit
                    .parse::<usize>()
                    .map_err(|_| Status::invalid_argument("invalid limit"))?
                    .clamp(1, 4096);
                serde_json::json!(self.state_machine.risk_orders(instrument, limit).await)
            }
            ["backstop", asset] => {
                let asset = asset
                    .parse::<u32>()
                    .map_err(|_| Status::invalid_argument("invalid asset"))?;
                serde_json::json!({
                    "user": crate::state::BACKSTOP_USER,
                    "account": self.state_machine.account_view(crate::state::BACKSTOP_USER, asset).await,
                    "positions": self.state_machine.positions_view(crate::state::BACKSTOP_USER).await,
                })
            }
            ["conditional", order_id] => {
                let order_id = order_id
                    .parse::<crate::types::OrderId>()
                    .map_err(|_| Status::invalid_argument("invalid order id"))?;
                serde_json::json!(
                    self.state_machine
                        .conditional(order_id)
                        .await
                        .map(crate::types::ConditionalOrderView::from)
                )
            }
            ["conditionals", user, limit] => {
                let user = user
                    .parse::<crate::types::UserId>()
                    .map_err(|_| Status::invalid_argument("invalid user"))?;
                let limit = limit
                    .parse::<usize>()
                    .map_err(|_| Status::invalid_argument("invalid limit"))?
                    .clamp(1, 256);
                let rows: Vec<crate::types::ConditionalOrderView> = self
                    .state_machine
                    .conditionals(user, limit)
                    .await
                    .into_iter()
                    .map(crate::types::ConditionalOrderView::from)
                    .collect();
                serde_json::json!(rows)
            }
            ["decision", decision_id] => {
                let decision_id = decision_id
                    .parse::<crate::types::DecisionId>()
                    .map_err(|_| Status::invalid_argument("invalid decision id"))?;
                serde_json::json!(
                    self.state_machine
                        .decision(decision_id)
                        .await
                        .map(crate::types::DecisionRecordView::from)
                )
            }
            ["triggerable", instrument, mark, limit] => {
                let instrument = instrument
                    .parse::<u32>()
                    .map_err(|_| Status::invalid_argument("invalid instrument"))?;
                let mark = mark
                    .parse::<matchengine_raft::order_book::Fixed>()
                    .map_err(|_| Status::invalid_argument("invalid mark"))?;
                let limit = limit
                    .parse::<usize>()
                    .map_err(|_| Status::invalid_argument("invalid limit"))?
                    .clamp(1, 4096);
                let rows: Vec<crate::types::ConditionalOrderView> = self
                    .state_machine
                    .triggerable(instrument, mark, None, limit)
                    .await
                    .into_iter()
                    .map(crate::types::ConditionalOrderView::from)
                    .collect();
                serde_json::json!(rows)
            }
            ["triggerable", instrument, mark, cursor, limit] => {
                let instrument = instrument
                    .parse::<u32>()
                    .map_err(|_| Status::invalid_argument("invalid instrument"))?;
                let mark = mark
                    .parse::<matchengine_raft::order_book::Fixed>()
                    .map_err(|_| Status::invalid_argument("invalid mark"))?;
                let cursor = cursor
                    .parse::<crate::types::OrderId>()
                    .map_err(|_| Status::invalid_argument("invalid cursor"))?;
                let limit = limit
                    .parse::<usize>()
                    .map_err(|_| Status::invalid_argument("invalid limit"))?
                    .clamp(1, 4096);
                let rows: Vec<crate::types::ConditionalOrderView> = self
                    .state_machine
                    .triggerable(instrument, mark, Some(cursor), limit)
                    .await
                    .into_iter()
                    .map(crate::types::ConditionalOrderView::from)
                    .collect();
                serde_json::json!(rows)
            }
            ["target", target] => {
                let target = target
                    .parse::<TargetId>()
                    .map_err(|_| Status::invalid_argument("invalid target"))?;
                serde_json::json!(self.state_machine.target_status(target).await)
            }
            ["orders", user, limit] | ["history_orders", user, limit] => {
                let user = user
                    .parse::<u64>()
                    .map_err(|_| Status::invalid_argument("invalid user"))?;
                let limit = limit
                    .parse::<usize>()
                    .map_err(|_| Status::invalid_argument("invalid limit"))?
                    .clamp(1, 1_000);
                let rows: Vec<crate::types::OrderViewJson> = self
                    .state_machine
                    .orders_for_user_before(user, u64::MAX, limit)
                    .await
                    .iter()
                    .map(crate::types::OrderViewJson::from)
                    .collect();
                serde_json::json!(rows)
            }
            ["orders_before", user, before, limit] => {
                let user = user
                    .parse::<u64>()
                    .map_err(|_| Status::invalid_argument("invalid user"))?;
                let before = before
                    .parse::<u64>()
                    .map_err(|_| Status::invalid_argument("invalid cursor"))?;
                let limit = limit
                    .parse::<usize>()
                    .map_err(|_| Status::invalid_argument("invalid limit"))?
                    .clamp(1, 1_000);
                let rows: Vec<crate::types::OrderViewJson> = self
                    .state_machine
                    .orders_for_user_before(user, before, limit)
                    .await
                    .iter()
                    .map(crate::types::OrderViewJson::from)
                    .collect();
                serde_json::json!(rows)
            }
            ["order_by_client_key", user, client_key] => {
                let user = user
                    .parse::<u64>()
                    .map_err(|_| Status::invalid_argument("invalid user"))?;
                let client_key = client_key
                    .parse::<u128>()
                    .map_err(|_| Status::invalid_argument("invalid client key"))?;
                let view = self
                    .state_machine
                    .order_by_client_key(user, client_key)
                    .await
                    .map(|view| crate::types::OrderViewJson::from(&view));
                serde_json::json!(view)
            }
            ["binding", target, sequence] => {
                let target = target
                    .parse::<TargetId>()
                    .map_err(|_| Status::invalid_argument("invalid target"))?;
                let sequence = sequence
                    .parse::<u64>()
                    .map_err(|_| Status::invalid_argument("invalid sequence"))?;
                let binding = self
                    .state_machine
                    .binding(target, sequence)
                    .await
                    .map(RouterBindingView::from);
                serde_json::json!(binding)
            }
            ["bindings", after, limit] => {
                let after = after
                    .parse::<u64>()
                    .map_err(|_| Status::invalid_argument("invalid binding cursor"))?;
                let limit = limit
                    .parse::<usize>()
                    .map_err(|_| Status::invalid_argument("invalid limit"))?
                    .clamp(1, 8192);
                let bindings: Vec<RouterBindingView> = self
                    .state_machine
                    .bindings_since(after, limit)
                    .await
                    .into_iter()
                    .map(RouterBindingView::from)
                    .collect();
                serde_json::json!(bindings)
            }
            ["bindings_page", after, limit] => {
                let after = after
                    .parse::<u64>()
                    .map_err(|_| Status::invalid_argument("invalid binding cursor"))?;
                let limit = limit
                    .parse::<usize>()
                    .map_err(|_| Status::invalid_argument("invalid limit"))?
                    .clamp(1, 8192);
                let page =
                    BindingPageView::from(self.state_machine.binding_page(after, limit).await);
                serde_json::json!(page)
            }
            ["posting", target, log_index, ordinal] => {
                let target = target
                    .parse::<TargetId>()
                    .map_err(|_| Status::invalid_argument("invalid target"))?;
                let log_index = log_index
                    .parse::<u64>()
                    .map_err(|_| Status::invalid_argument("invalid log index"))?;
                let ordinal = ordinal
                    .parse::<u32>()
                    .map_err(|_| Status::invalid_argument("invalid ordinal"))?;
                serde_json::json!(
                    self.state_machine
                        .posting_applied(target, log_index, ordinal)
                        .await
                )
            }
            ["bridge", transfer_id] => {
                let transfer_id = transfer_id
                    .parse::<crate::types::TransferId>()
                    .map_err(|_| Status::invalid_argument("invalid bridge transfer id"))?;
                serde_json::json!(
                    self.state_machine
                        .bridge_transfer(transfer_id)
                        .await
                        .map(|transfer| BridgeTransferView::from(&transfer))
                )
            }
            ["bridges", "user", user, limit] => {
                let user = user
                    .parse::<crate::types::UserId>()
                    .map_err(|_| Status::invalid_argument("invalid user"))?;
                let limit = limit
                    .parse::<usize>()
                    .map_err(|_| Status::invalid_argument("invalid limit"))?
                    .clamp(1, 4096);
                let rows: Vec<BridgeTransferView> = self
                    .state_machine
                    .bridge_transfers_for_user(user, limit)
                    .await
                    .iter()
                    .map(BridgeTransferView::from)
                    .collect();
                serde_json::json!(rows)
            }
            ["bridges", "pending", limit] => {
                let limit = limit
                    .parse::<usize>()
                    .map_err(|_| Status::invalid_argument("invalid limit"))?
                    .clamp(1, 4096);
                let transfers: Vec<BridgeTransferView> = self
                    .state_machine
                    .pending_bridge_transfers(limit)
                    .await
                    .iter()
                    .map(BridgeTransferView::from)
                    .collect();
                serde_json::json!(transfers)
            }
            ["bridges", state, limit] => {
                let state = match *state {
                    "complete" => Some(crate::types::BridgeState::Complete),
                    "failed" => Some(crate::types::BridgeState::Failed),
                    "all" => None,
                    _ => return Err(Status::invalid_argument("invalid bridge state")),
                };
                let limit = limit
                    .parse::<usize>()
                    .map_err(|_| Status::invalid_argument("invalid limit"))?
                    .clamp(1, 4096);
                let transfers: Vec<BridgeTransferView> = self
                    .state_machine
                    .bridge_transfers_by_state(state, limit)
                    .await
                    .iter()
                    .map(BridgeTransferView::from)
                    .collect();
                serde_json::json!(transfers)
            }
            ["bridge_stats"] => serde_json::json!(self.state_machine.bridge_stats().await),
            ["bridge_liability", asset] => {
                let asset = asset
                    .parse::<crate::types::AssetId>()
                    .map_err(|_| Status::invalid_argument("invalid asset"))?;
                serde_json::json!(self.state_machine.bridge_liability(asset).await)
            }
            ["bridge_backing", asset] => {
                let asset = asset
                    .parse::<crate::types::AssetId>()
                    .map_err(|_| Status::invalid_argument("invalid asset"))?;
                serde_json::json!(self.state_machine.bridge_backing(asset).await)
            }
            ["outbox", limit] => {
                let limit = limit
                    .parse::<usize>()
                    .map_err(|_| Status::invalid_argument("invalid limit"))?
                    .clamp(1, 4096);
                let records: Vec<OutboxRecordView> = self
                    .state_machine
                    .pending_outbox(limit)
                    .await
                    .into_iter()
                    .map(OutboxRecordView::from)
                    .collect();
                serde_json::json!(records)
            }
            _ => {
                return Err(Status::invalid_argument(format!(
                    "unknown read key {:?}",
                    request.key
                )));
            }
        };
        let payload =
            serde_json::to_vec(&value).map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(ReadResponse {
            payload: payload.into(),
            seq: self.state_machine.seq().await,
        }))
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
        let limit = request.limit.clamp(1, 4096) as usize;
        let _permit = self.admit_read(page_cost(limit))?;
        self.ensure_read_seq(request.min_seq).await?;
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
            // Charge each preview scan separately and release the permit
            // while the long-poll sleeps on the applied-sequence watch.
            let (records, seq) = {
                let _permit = self.admit_read(page_cost(limit))?;
                self.state_machine
                    .claimable_outbox_page(worker, now_ms, limit, &request.targets)
                    .await
            };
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
            let (probe, mut seq) = {
                let _permit = self.admit_read(1)?;
                self.state_machine.wait_orders_probe_with_seq(&waits).await
            };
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
                let (views, current_seq) = {
                    let _permit = self.admit_read(1)?;
                    self.state_machine.order_views_with_seq(&ids).await
                };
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
        if !matches!(response.outcome, crate::types::PerpOutcome::OutboxClaimed) {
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
    /// The cell's read budget, shared with the optional status listener so
    /// `/metrics` and `/console/api/summary` report the same counters.
    pub read_budget: Arc<ReadBudget>,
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

/// Serves `LedgerApi` on a specific address with the default read budget.
pub async fn spawn_at(
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
    addr: SocketAddr,
    api_port_offset: u16,
) -> io::Result<ApiHandle> {
    spawn_at_with_read_budget(
        raft,
        state_machine,
        addr,
        api_port_offset,
        Arc::new(ReadBudget::default()),
    )
    .await
}

/// Serves `LedgerApi` on a specific address with an explicit per-cell read
/// budget. The budget handle is returned in [`ApiHandle::read_budget`] so the
/// status listener can report the same counters.
pub async fn spawn_at_with_read_budget(
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
    addr: SocketAddr,
    api_port_offset: u16,
    read_budget: Arc<ReadBudget>,
) -> io::Result<ApiHandle> {
    spawn_at_with_read_budget_and_user_ranges(
        raft,
        state_machine,
        addr,
        api_port_offset,
        read_budget,
        UserRangeSet::default(),
    )
    .await
}

/// Serves `LedgerApi` with an explicit read budget and user-range ownership
/// filter.
pub async fn spawn_at_with_read_budget_and_user_ranges(
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
    addr: SocketAddr,
    api_port_offset: u16,
    read_budget: Arc<ReadBudget>,
    user_ranges: UserRangeSet,
) -> io::Result<ApiHandle> {
    let listener = TcpListener::bind(addr).await?;
    let addr = listener.local_addr()?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let batcher = SubmitBatcher::spawn(raft.clone(), addr.port(), api_port_offset);
    let service = LedgerApiService::with_read_budget_and_user_ranges(
        raft,
        state_machine,
        addr.port(),
        api_port_offset,
        batcher,
        Arc::clone(&read_budget),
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
            .add_service(LedgerApiServer::new(service))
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
        read_budget,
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
    use openraft::BasicNode;
    use openraft::error::ForwardReason;
    use openraft::error::ForwardToLeader;

    use super::UserRangeSet;
    use super::api_addr_from_raft;
    use super::forward_status;
    use crate::PerpTypeConfig;
    use crate::types::PerpCommand;
    use matchengine_raft::order_book::Fixed;

    #[test]
    fn user_ranges_accept_owned_users_and_reject_wrong_shard_writes() {
        let ranges = UserRangeSet::new(vec![
            UserRangeSet::parse("0:1000").unwrap(),
            UserRangeSet::parse("18446744073709551614:").unwrap(),
        ]);
        assert!(ranges.contains(0));
        assert!(ranges.contains(999));
        assert!(!ranges.contains(1000));
        assert!(ranges.contains(u64::MAX - 1));
        assert!(ranges.contains(u64::MAX));
        let allowed = PerpCommand::CreditCollateral {
            transfer_id: 1,
            user: 999,
            asset: 1,
            amount: Fixed::from_units(1),
        };
        assert!(ranges.check_command(&allowed).is_ok());
        let rejected = PerpCommand::CreditCollateral {
            transfer_id: 2,
            user: 1000,
            asset: 1,
            amount: Fixed::from_units(1),
        };
        assert!(ranges.check_command(&rejected).is_err());
        assert!(UserRangeSet::parse("10:10").is_err());
    }

    #[test]
    fn follower_redirect_names_the_leaders_per_node_api_port() {
        let status = forward_status(
            ForwardToLeader::<PerpTypeConfig> {
                leader_id: Some(1),
                leader_node: Some(BasicNode::new("127.0.0.1:7201")),
                reason: ForwardReason::NotLeader,
            },
            7201,
            100,
        );
        assert_eq!(
            status
                .metadata()
                .get("leader-addr")
                .expect("leader-addr metadata")
                .to_str()
                .unwrap(),
            "127.0.0.1:7101"
        );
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
        assert_eq!(
            "127.0.0.1:7100",
            api_addr_from_raft("127.0.0.1:7200", 7100, 100)
        );
        assert_eq!(
            "127.0.0.1:7101",
            api_addr_from_raft("127.0.0.1:7201", 7101, 100)
        );
        assert_eq!(
            "127.0.0.1:7100",
            api_addr_from_raft("127.0.0.1:7201", 7100, 0)
        );
        assert_eq!("no-port", api_addr_from_raft("no-port", 7100, 1));
    }
}
