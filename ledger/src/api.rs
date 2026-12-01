//! Internal gRPC ledger API.
//!
//! The protobuf envelope carries a `bytes` field; the command/response body is
//! the versioned postcard payload from [`crate::wire`]. There is no JSON on
//! this path.

use std::io;
use std::net::SocketAddr;

use openraft::error::ClientWriteError;
use openraft::error::ForwardToLeader;
use openraft::error::RaftError;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::Request;
use tonic::Response;
use tonic::Status;
use tonic::metadata::MetadataValue;
use tonic::transport::Server;

use crate::LedgerRaft;
use crate::LedgerStateMachine;
use crate::types::AccountView;
use crate::wire;
use crate::wire::decode_command;
use crate::wire::decode_value;
use crate::wire::encode_response;
use crate::wire::encode_value;

pub mod pb {
    tonic::include_proto!("matchengine.ledger.v1");
}

use pb::AccountRequest;
use pb::AccountResponse;
use pb::SubmitRequest;
use pb::SubmitResponse;
use pb::ledger_api_server::LedgerApi;
use pb::ledger_api_server::LedgerApiServer;

#[derive(Clone)]
pub struct LedgerApiService {
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
}

impl LedgerApiService {
    pub fn new(raft: LedgerRaft, state_machine: LedgerStateMachine) -> Self {
        Self {
            raft,
            state_machine,
        }
    }

    async fn account(&self, user: u64, asset: u32) -> AccountView {
        self.state_machine.state().await.account_view(user, asset)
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

        match self.raft.client_write(command).await {
            Ok(response) => {
                let mut buffer = Vec::with_capacity(64);
                encode_response(&response.data, &mut buffer)
                    .map_err(|error| Status::internal(error.to_string()))?;
                Ok(Response::new(SubmitResponse { response: buffer }))
            }
            Err(error) => Err(map_client_write_error(error)),
        }
    }

    async fn get_account(
        &self,
        request: Request<AccountRequest>,
    ) -> Result<Response<AccountResponse>, Status> {
        let request = request.get_ref();
        let view = self.account(request.user, request.asset).await;
        let mut buffer = Vec::with_capacity(32);
        encode_value(&view, &mut buffer).map_err(|error| Status::internal(error.to_string()))?;
        Ok(Response::new(AccountResponse { payload: buffer }))
    }
}

fn map_client_write_error(
    error: RaftError<crate::LedgerTypeConfig, ClientWriteError<crate::LedgerTypeConfig>>,
) -> Status {
    match error {
        RaftError::APIError(
            ClientWriteError::ForwardToLeader(forward)
            | ClientWriteError::LogEntryDiscarded(forward),
        ) => forward_status(forward),
        RaftError::APIError(other) => Status::internal(other.to_string()),
        RaftError::Fatal(fatal) => Status::unavailable(fatal.to_string()),
    }
}

fn forward_status(forward: ForwardToLeader<crate::LedgerTypeConfig>) -> Status {
    let mut status = Status::failed_precondition("not leader");
    if let Some(leader_id) = forward.leader_id
        && let Ok(value) = MetadataValue::try_from(leader_id.to_string())
    {
        status.metadata_mut().insert("leader-id", value);
    }
    if let Some(node) = forward.leader_node
        && let Ok(value) = MetadataValue::try_from(node.addr.as_str())
    {
        status.metadata_mut().insert("leader-addr", value);
    }
    status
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
    spawn_at(raft, state_machine, SocketAddr::from(([127, 0, 0, 1], 0))).await
}

/// Serves `LedgerApi` on a specific address.
pub async fn spawn_at(
    raft: LedgerRaft,
    state_machine: LedgerStateMachine,
    addr: SocketAddr,
) -> io::Result<ApiHandle> {
    let listener = TcpListener::bind(addr).await?;
    let addr = listener.local_addr()?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let service = LedgerApiService::new(raft, state_machine);

    let join = tokio::spawn(async move {
        Server::builder()
            .add_service(LedgerApiServer::new(service))
            .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                let _ = shutdown_rx.await;
            })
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
