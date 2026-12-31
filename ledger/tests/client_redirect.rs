//! The follower redirect path used by a multi-voter API Service.

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicU32;
use std::sync::atomic::Ordering;

use matchengine_ledger::api::pb::AccountRequest;
use matchengine_ledger::api::pb::AccountResponse;
use matchengine_ledger::api::pb::AddLearnerRequest;
use matchengine_ledger::api::pb::AdminReply;
use matchengine_ledger::api::pb::AwaitPendingRequest;
use matchengine_ledger::api::pb::ChangeMembershipRequest;
use matchengine_ledger::api::pb::CursorRequest;
use matchengine_ledger::api::pb::CursorResponse;
use matchengine_ledger::api::pb::GridCandidatesRequest;
use matchengine_ledger::api::pb::GridCandidatesResponse;
use matchengine_ledger::api::pb::GridTransfersRequest;
use matchengine_ledger::api::pb::GridTransfersResponse;
use matchengine_ledger::api::pb::GridsRequest;
use matchengine_ledger::api::pb::GridsResponse;
use matchengine_ledger::api::pb::InitRequest;
use matchengine_ledger::api::pb::ListOrdersRequest;
use matchengine_ledger::api::pb::OrderRequest;
use matchengine_ledger::api::pb::OrderResponse;
use matchengine_ledger::api::pb::OrdersByIdRequest;
use matchengine_ledger::api::pb::OrdersByIdResponse;
use matchengine_ledger::api::pb::OrdersResponse;
use matchengine_ledger::api::pb::OutboxClaimRequest;
use matchengine_ledger::api::pb::OutboxRequest;
use matchengine_ledger::api::pb::OutboxResponse;
use matchengine_ledger::api::pb::PendingAmendsRequest;
use matchengine_ledger::api::pb::PendingAmendsResponse;
use matchengine_ledger::api::pb::ProjectionFeedRequest;
use matchengine_ledger::api::pb::ProjectionFeedResponse;
use matchengine_ledger::api::pb::ProjectionSnapshotRequest;
use matchengine_ledger::api::pb::ProjectionSnapshotResponse;
use matchengine_ledger::api::pb::SequenceRequest;
use matchengine_ledger::api::pb::StateDigestRequest;
use matchengine_ledger::api::pb::StateDigestResponse;
use matchengine_ledger::api::pb::SubmitBatchRequest;
use matchengine_ledger::api::pb::SubmitBatchResponse;
use matchengine_ledger::api::pb::SubmitRequest;
use matchengine_ledger::api::pb::SubmitResponse;
use matchengine_ledger::api::pb::TargetStatusRequest;
use matchengine_ledger::api::pb::TargetStatusResponse;
use matchengine_ledger::api::pb::TransferLeaderRequest;
use matchengine_ledger::api::pb::WaitOrdersRequest;
use matchengine_ledger::api::pb::WaitOrdersResponse;
use matchengine_ledger::api::pb::ledger_api_server::LedgerApi;
use matchengine_ledger::api::pb::ledger_api_server::LedgerApiServer;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::types::AccountView;
use matchengine_ledger::types::LedgerCommand;
use matchengine_ledger::types::LedgerOutcome;
use matchengine_ledger::types::LedgerResponse;
use matchengine_ledger::wire::encode_response;
use matchengine_ledger::wire::encode_value;
use matchengine_raft::order_book::Fixed;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tonic::Request;
use tonic::Response;
use tonic::Status;
use tonic::metadata::MetadataValue;
use tonic::transport::server::TcpIncoming;

struct Follower {
    leader: String,
    hits: Arc<AtomicU32>,
}

impl Follower {
    fn redirect(&self) -> Status {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let mut status = Status::failed_precondition("not leader");
        status
            .metadata_mut()
            .insert("leader-id", MetadataValue::try_from("2").unwrap());
        status.metadata_mut().insert(
            "leader-addr",
            MetadataValue::try_from(self.leader.as_str()).unwrap(),
        );
        status
    }
}

#[tonic::async_trait]
impl LedgerApi for Follower {
    async fn submit(
        &self,
        _request: Request<SubmitRequest>,
    ) -> Result<Response<SubmitResponse>, Status> {
        Err(self.redirect())
    }

    async fn submit_batch(
        &self,
        _request: Request<SubmitBatchRequest>,
    ) -> Result<Response<SubmitBatchResponse>, Status> {
        Err(self.redirect())
    }

    async fn get_account(
        &self,
        _request: Request<AccountRequest>,
    ) -> Result<Response<AccountResponse>, Status> {
        Err(self.redirect())
    }

    async fn get_state_digest(
        &self,
        _request: Request<StateDigestRequest>,
    ) -> Result<Response<StateDigestResponse>, Status> {
        Err(self.redirect())
    }

    async fn get_order(
        &self,
        _request: Request<OrderRequest>,
    ) -> Result<Response<OrderResponse>, Status> {
        Err(self.redirect())
    }

    async fn get_orders(
        &self,
        _request: Request<OrdersByIdRequest>,
    ) -> Result<Response<OrdersByIdResponse>, Status> {
        Err(self.redirect())
    }

    async fn get_order_by_sequence(
        &self,
        _request: Request<SequenceRequest>,
    ) -> Result<Response<OrderResponse>, Status> {
        Err(self.redirect())
    }

    async fn list_orders(
        &self,
        _request: Request<ListOrdersRequest>,
    ) -> Result<Response<OrdersResponse>, Status> {
        Err(self.redirect())
    }

    async fn get_cursor(
        &self,
        _request: Request<CursorRequest>,
    ) -> Result<Response<CursorResponse>, Status> {
        Err(self.redirect())
    }

    async fn get_target_status(
        &self,
        _request: Request<TargetStatusRequest>,
    ) -> Result<Response<TargetStatusResponse>, Status> {
        Err(self.redirect())
    }

    async fn projection_feed(
        &self,
        _request: Request<ProjectionFeedRequest>,
    ) -> Result<Response<ProjectionFeedResponse>, Status> {
        Err(self.redirect())
    }

    async fn projection_snapshot(
        &self,
        _request: Request<ProjectionSnapshotRequest>,
    ) -> Result<Response<ProjectionSnapshotResponse>, Status> {
        Err(self.redirect())
    }

    async fn pending_outbox(
        &self,
        _request: Request<OutboxRequest>,
    ) -> Result<Response<OutboxResponse>, Status> {
        Err(self.redirect())
    }

    async fn await_pending(
        &self,
        _request: Request<AwaitPendingRequest>,
    ) -> Result<Response<OutboxResponse>, Status> {
        Err(self.redirect())
    }

    async fn wait_orders(
        &self,
        _request: Request<WaitOrdersRequest>,
    ) -> Result<Response<WaitOrdersResponse>, Status> {
        Err(self.redirect())
    }

    async fn pending_amends(
        &self,
        _request: Request<PendingAmendsRequest>,
    ) -> Result<Response<PendingAmendsResponse>, Status> {
        Err(self.redirect())
    }

    async fn list_grids(
        &self,
        _request: Request<GridsRequest>,
    ) -> Result<Response<GridsResponse>, Status> {
        Err(self.redirect())
    }

    async fn grid_decision_candidates(
        &self,
        _request: Request<GridCandidatesRequest>,
    ) -> Result<Response<GridCandidatesResponse>, Status> {
        Err(self.redirect())
    }

    async fn list_grid_transfers(
        &self,
        _request: Request<GridTransfersRequest>,
    ) -> Result<Response<GridTransfersResponse>, Status> {
        Err(self.redirect())
    }

    async fn claim_outbox(
        &self,
        _request: Request<OutboxClaimRequest>,
    ) -> Result<Response<OutboxResponse>, Status> {
        Err(self.redirect())
    }

    async fn init(&self, _request: Request<InitRequest>) -> Result<Response<AdminReply>, Status> {
        Err(Status::unimplemented("init"))
    }

    async fn add_learner(
        &self,
        _request: Request<AddLearnerRequest>,
    ) -> Result<Response<AdminReply>, Status> {
        Err(Status::unimplemented("add_learner"))
    }

    async fn change_membership(
        &self,
        _request: Request<ChangeMembershipRequest>,
    ) -> Result<Response<AdminReply>, Status> {
        Err(Status::unimplemented("change_membership"))
    }

    async fn transfer_leader(
        &self,
        _request: Request<TransferLeaderRequest>,
    ) -> Result<Response<AdminReply>, Status> {
        Err(Status::unimplemented("transfer_leader"))
    }
}

struct Leader {
    hits: Arc<AtomicU32>,
    account_hits: Arc<AtomicU32>,
}

#[tonic::async_trait]
impl LedgerApi for Leader {
    async fn submit(
        &self,
        _request: Request<SubmitRequest>,
    ) -> Result<Response<SubmitResponse>, Status> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let mut payload = Vec::new();
        encode_response(
            &LedgerResponse {
                seq: 7,
                outcome: LedgerOutcome::Empty,
                records: Vec::new(),
                batch: Vec::new(),
            },
            &mut payload,
        )
        .unwrap();
        Ok(Response::new(SubmitResponse {
            response: payload.into(),
        }))
    }

    async fn submit_batch(
        &self,
        request: Request<SubmitBatchRequest>,
    ) -> Result<Response<SubmitBatchResponse>, Status> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let mut responses = Vec::with_capacity(request.get_ref().commands.len());
        for _ in 0..request.get_ref().commands.len() {
            let mut payload = Vec::new();
            encode_response(
                &LedgerResponse {
                    seq: 7,
                    outcome: LedgerOutcome::Empty,
                    records: Vec::new(),
                    batch: Vec::new(),
                },
                &mut payload,
            )
            .unwrap();
            responses.push(payload.into());
        }
        Ok(Response::new(SubmitBatchResponse { responses, seq: 7 }))
    }

    async fn get_account(
        &self,
        _request: Request<AccountRequest>,
    ) -> Result<Response<AccountResponse>, Status> {
        self.account_hits.fetch_add(1, Ordering::SeqCst);
        let mut payload = Vec::new();
        encode_value(
            &AccountView {
                available: Fixed::from_units(10),
                held: Fixed::ZERO,
                seq: 7,
            },
            &mut payload,
        )
        .unwrap();
        Ok(Response::new(AccountResponse {
            payload: payload.into(),
        }))
    }

    async fn get_state_digest(
        &self,
        _request: Request<StateDigestRequest>,
    ) -> Result<Response<StateDigestResponse>, Status> {
        let mut payload = Vec::new();
        encode_value(
            &matchengine_raft::store::backup::StateDigest {
                hash: "test-digest".to_string(),
                seq: 7,
                counts: Default::default(),
            },
            &mut payload,
        )
        .unwrap();
        Ok(Response::new(StateDigestResponse {
            payload: payload.into(),
        }))
    }

    async fn get_order(
        &self,
        _request: Request<OrderRequest>,
    ) -> Result<Response<OrderResponse>, Status> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let mut payload = Vec::new();
        encode_value(
            &Option::<matchengine_ledger::types::OrderView>::None,
            &mut payload,
        )
        .unwrap();
        Ok(Response::new(OrderResponse {
            payload: payload.into(),
        }))
    }

    async fn get_orders(
        &self,
        _request: Request<OrdersByIdRequest>,
    ) -> Result<Response<OrdersByIdResponse>, Status> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let mut payload = Vec::new();
        encode_value(
            &Vec::<Option<matchengine_ledger::types::OrderView>>::new(),
            &mut payload,
        )
        .unwrap();
        Ok(Response::new(OrdersByIdResponse {
            payload: payload.into(),
            seq: 7,
        }))
    }

    async fn get_order_by_sequence(
        &self,
        _request: Request<SequenceRequest>,
    ) -> Result<Response<OrderResponse>, Status> {
        Err(Status::unimplemented("get_order_by_sequence"))
    }

    async fn list_orders(
        &self,
        _request: Request<ListOrdersRequest>,
    ) -> Result<Response<OrdersResponse>, Status> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let mut payload = Vec::new();
        encode_value(
            &Vec::<matchengine_ledger::types::ReconcileOrder>::new(),
            &mut payload,
        )
        .unwrap();
        Ok(Response::new(OrdersResponse {
            payload: payload.into(),
            seq: 7,
        }))
    }

    async fn get_cursor(
        &self,
        _request: Request<CursorRequest>,
    ) -> Result<Response<CursorResponse>, Status> {
        Err(Status::unimplemented("get_cursor"))
    }

    async fn get_target_status(
        &self,
        _request: Request<TargetStatusRequest>,
    ) -> Result<Response<TargetStatusResponse>, Status> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let mut payload = Vec::new();
        encode_value(
            &Option::<matchengine_ledger::types::TargetStatus>::None,
            &mut payload,
        )
        .unwrap();
        Ok(Response::new(TargetStatusResponse {
            payload: payload.into(),
            seq: 7,
        }))
    }

    async fn projection_feed(
        &self,
        _request: Request<ProjectionFeedRequest>,
    ) -> Result<Response<ProjectionFeedResponse>, Status> {
        Err(Status::unimplemented("projection_feed"))
    }

    async fn projection_snapshot(
        &self,
        _request: Request<ProjectionSnapshotRequest>,
    ) -> Result<Response<ProjectionSnapshotResponse>, Status> {
        Err(Status::unimplemented("projection_snapshot"))
    }

    async fn pending_outbox(
        &self,
        _request: Request<OutboxRequest>,
    ) -> Result<Response<OutboxResponse>, Status> {
        Err(Status::unimplemented("pending_outbox"))
    }

    async fn await_pending(
        &self,
        _request: Request<AwaitPendingRequest>,
    ) -> Result<Response<OutboxResponse>, Status> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let mut payload = Vec::new();
        encode_value(
            &Vec::<matchengine_ledger::types::OutboxRecord>::new(),
            &mut payload,
        )
        .unwrap();
        Ok(Response::new(OutboxResponse {
            payload: payload.into(),
            seq: 0,
        }))
    }

    async fn wait_orders(
        &self,
        request: Request<WaitOrdersRequest>,
    ) -> Result<Response<WaitOrdersResponse>, Status> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let waits: Vec<matchengine_ledger::types::WaitOrder> =
            matchengine_ledger::wire::decode_value(&request.get_ref().payload)
                .map_err(|error| Status::invalid_argument(error.to_string()))?;
        let views = vec![None::<matchengine_ledger::types::OrderView>; waits.len()];
        let mut payload = Vec::new();
        encode_value(&views, &mut payload).unwrap();
        Ok(Response::new(WaitOrdersResponse {
            payload: payload.into(),
            seq: 7,
        }))
    }

    async fn pending_amends(
        &self,
        _request: Request<PendingAmendsRequest>,
    ) -> Result<Response<PendingAmendsResponse>, Status> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let mut payload = Vec::new();
        encode_value(
            &Vec::<matchengine_ledger::types::OrderView>::new(),
            &mut payload,
        )
        .unwrap();
        Ok(Response::new(PendingAmendsResponse {
            payload: payload.into(),
            seq: 7,
        }))
    }

    async fn list_grids(
        &self,
        _request: Request<GridsRequest>,
    ) -> Result<Response<GridsResponse>, Status> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let mut payload = Vec::new();
        encode_value(
            &matchengine_ledger::grid::GridListView {
                policy: matchengine_ledger::grid::GridPolicy::default(),
                grids: Vec::new(),
            },
            &mut payload,
        )
        .unwrap();
        Ok(Response::new(GridsResponse {
            payload: payload.into(),
            seq: 7,
        }))
    }

    async fn grid_decision_candidates(
        &self,
        _request: Request<GridCandidatesRequest>,
    ) -> Result<Response<GridCandidatesResponse>, Status> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let mut payload = Vec::new();
        encode_value(
            &matchengine_ledger::grid::GridCandidatePage {
                policy: matchengine_ledger::grid::GridPolicy::default(),
                candidates: Vec::new(),
                next_after_strategy_id: None,
            },
            &mut payload,
        )
        .unwrap();
        Ok(Response::new(GridCandidatesResponse {
            payload: payload.into(),
            seq: 7,
        }))
    }

    async fn list_grid_transfers(
        &self,
        _request: Request<GridTransfersRequest>,
    ) -> Result<Response<GridTransfersResponse>, Status> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let mut payload = Vec::new();
        encode_value(
            &Vec::<matchengine_ledger::grid::GridTransferRecord>::new(),
            &mut payload,
        )
        .unwrap();
        Ok(Response::new(GridTransfersResponse {
            payload: payload.into(),
            seq: 7,
        }))
    }

    async fn claim_outbox(
        &self,
        _request: Request<OutboxClaimRequest>,
    ) -> Result<Response<OutboxResponse>, Status> {
        self.hits.fetch_add(1, Ordering::SeqCst);
        let mut payload = Vec::new();
        encode_value(
            &Vec::<matchengine_ledger::types::OutboxRecord>::new(),
            &mut payload,
        )
        .unwrap();
        Ok(Response::new(OutboxResponse {
            payload: payload.into(),
            seq: 0,
        }))
    }

    async fn init(&self, _request: Request<InitRequest>) -> Result<Response<AdminReply>, Status> {
        Err(Status::unimplemented("init"))
    }

    async fn add_learner(
        &self,
        _request: Request<AddLearnerRequest>,
    ) -> Result<Response<AdminReply>, Status> {
        Err(Status::unimplemented("add_learner"))
    }

    async fn change_membership(
        &self,
        _request: Request<ChangeMembershipRequest>,
    ) -> Result<Response<AdminReply>, Status> {
        Err(Status::unimplemented("change_membership"))
    }

    async fn transfer_leader(
        &self,
        _request: Request<TransferLeaderRequest>,
    ) -> Result<Response<AdminReply>, Status> {
        Err(Status::unimplemented("transfer_leader"))
    }
}

async fn serve<S>(service: S) -> (SocketAddr, tokio::task::JoinHandle<()>)
where
    S: LedgerApi + Send + Sync + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    (addr, serve_listener(listener, service))
}

async fn serve_controlled<S>(
    addr: Option<SocketAddr>,
    service: S,
) -> (SocketAddr, oneshot::Sender<()>, tokio::task::JoinHandle<()>)
where
    S: LedgerApi + Send + Sync + 'static,
{
    let listener = TcpListener::bind(addr.unwrap_or_else(|| "127.0.0.1:0".parse().unwrap()))
        .await
        .unwrap();
    let addr = listener.local_addr().unwrap();
    let (shutdown_tx, shutdown_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(LedgerApiServer::new(service))
            .serve_with_incoming_shutdown(
                TcpIncoming::from(listener).with_nodelay(Some(true)),
                async {
                    let _ = shutdown_rx.await;
                },
            )
            .await
            .unwrap();
    });
    (addr, shutdown_tx, task)
}

fn serve_listener<S>(listener: TcpListener, service: S) -> tokio::task::JoinHandle<()>
where
    S: LedgerApi + Send + Sync + 'static,
{
    tokio::spawn(async move {
        tonic::transport::Server::builder()
            .add_service(LedgerApiServer::new(service))
            .serve_with_incoming(TcpIncoming::from(listener).with_nodelay(Some(true)))
            .await
            .unwrap();
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_follower_redirect_is_followed_and_cached() {
    let leader_hits = Arc::new(AtomicU32::new(0));
    let follower_hits = Arc::new(AtomicU32::new(0));
    let (leader_addr, leader_task) = serve(Leader {
        hits: leader_hits.clone(),
        account_hits: Arc::new(AtomicU32::new(0)),
    })
    .await;
    let (follower_addr, follower_task) = serve(Follower {
        leader: leader_addr.to_string(),
        hits: follower_hits.clone(),
    })
    .await;

    let mut client = LedgerClient::connect_uri(&follower_addr.to_string())
        .await
        .unwrap();
    let deposit = || LedgerCommand::Deposit {
        user: 1,
        asset: 1,
        amount: Fixed::from_units(1),
        external_ref: 1,
    };

    let first = client.submit(&deposit()).await.unwrap();
    assert_eq!(7, first.seq);
    let second = client.submit(&deposit()).await.unwrap();
    assert_eq!(7, second.seq);

    assert_eq!(1, follower_hits.load(Ordering::SeqCst));
    assert_eq!(2, leader_hits.load(Ordering::SeqCst));

    leader_task.abort();
    follower_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_dead_cached_leader_reconnects_after_restart() {
    let leader_hits = Arc::new(AtomicU32::new(0));
    let follower_hits = Arc::new(AtomicU32::new(0));
    let (leader_addr, leader_shutdown, leader_task) = serve_controlled(
        None,
        Leader {
            hits: leader_hits.clone(),
            account_hits: Arc::new(AtomicU32::new(0)),
        },
    )
    .await;
    let (follower_addr, follower_task) = serve(Follower {
        leader: leader_addr.to_string(),
        hits: follower_hits.clone(),
    })
    .await;

    let mut client = LedgerClient::connect_uri(&follower_addr.to_string())
        .await
        .unwrap();
    let deposit = || LedgerCommand::Deposit {
        user: 1,
        asset: 1,
        amount: Fixed::from_units(1),
        external_ref: 1,
    };
    client.submit(&deposit()).await.unwrap();
    assert_eq!(leader_hits.load(Ordering::SeqCst), 1);
    assert_eq!(follower_hits.load(Ordering::SeqCst), 1);

    // Replace the cached leader at the same address. The old HTTP/2
    // connection is dead; the next call must not stay pinned to it.
    let _ = leader_shutdown.send(());
    let _ = leader_task.await;
    let replacement_hits = Arc::new(AtomicU32::new(0));
    let (_, replacement_shutdown, replacement) = serve_controlled(
        Some(leader_addr),
        Leader {
            hits: replacement_hits.clone(),
            account_hits: Arc::new(AtomicU32::new(0)),
        },
    )
    .await;

    client.submit(&deposit()).await.unwrap();
    assert_eq!(replacement_hits.load(Ordering::SeqCst), 1);

    let _ = replacement_shutdown.send(());
    let _ = replacement.await;
    follower_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn wait_orders_follows_the_leader_redirect() {
    let leader_hits = Arc::new(AtomicU32::new(0));
    let follower_hits = Arc::new(AtomicU32::new(0));
    let (leader_addr, leader_task) = serve(Leader {
        hits: leader_hits.clone(),
        account_hits: Arc::new(AtomicU32::new(0)),
    })
    .await;
    let (follower_addr, follower_task) = serve(Follower {
        leader: leader_addr.to_string(),
        hits: follower_hits.clone(),
    })
    .await;

    let client = LedgerClient::connect_uri(&follower_addr.to_string())
        .await
        .unwrap();
    let views = client
        .wait_orders(&[matchengine_ledger::types::WaitOrder {
            order_id: 1,
            kind: matchengine_ledger::types::OutboxKind::Submit,
            wait_ms: 0,
        }])
        .await
        .unwrap();
    assert_eq!(views, vec![None]);
    assert_eq!(1, follower_hits.load(Ordering::SeqCst));
    assert_eq!(1, leader_hits.load(Ordering::SeqCst));

    leader_task.abort();
    follower_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn submit_batch_follows_the_leader_redirect() {
    let leader_hits = Arc::new(AtomicU32::new(0));
    let follower_hits = Arc::new(AtomicU32::new(0));
    let (leader_addr, leader_task) = serve(Leader {
        hits: leader_hits.clone(),
        account_hits: Arc::new(AtomicU32::new(0)),
    })
    .await;
    let (follower_addr, follower_task) = serve(Follower {
        leader: leader_addr.to_string(),
        hits: follower_hits.clone(),
    })
    .await;

    let client = LedgerClient::connect_uri(&follower_addr.to_string())
        .await
        .unwrap();
    let commands = [
        LedgerCommand::Deposit {
            user: 1,
            asset: 1,
            amount: Fixed::from_units(1),
            external_ref: 1,
        },
        LedgerCommand::Deposit {
            user: 1,
            asset: 1,
            amount: Fixed::from_units(1),
            external_ref: 2,
        },
    ];

    let responses = client.submit_batch_shared(&commands).await.unwrap();
    assert_eq!(responses.len(), commands.len());
    assert!(
        responses
            .iter()
            .all(|response| matches!(response.outcome, LedgerOutcome::Empty))
    );
    assert_eq!(1, follower_hits.load(Ordering::SeqCst));
    assert_eq!(1, leader_hits.load(Ordering::SeqCst));

    // The redirected leader is cached for the next batch.
    let responses = client.submit_batch_shared(&commands).await.unwrap();
    assert_eq!(responses.len(), commands.len());
    assert_eq!(1, follower_hits.load(Ordering::SeqCst));
    assert_eq!(2, leader_hits.load(Ordering::SeqCst));

    leader_task.abort();
    follower_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claim_outbox_follows_the_leader_redirect() {
    let leader_hits = Arc::new(AtomicU32::new(0));
    let (leader_addr, leader_task) = serve(Leader {
        hits: leader_hits.clone(),
        account_hits: Arc::new(AtomicU32::new(0)),
    })
    .await;
    let (follower_addr, follower_task) = serve(Follower {
        leader: leader_addr.to_string(),
        hits: Arc::new(AtomicU32::new(0)),
    })
    .await;

    let client = LedgerClient::connect_uri(&follower_addr.to_string())
        .await
        .unwrap();
    let records = client.claim_outbox(5, 1_000, 500, 16, &[1]).await.unwrap();
    assert!(records.is_empty());
    assert_eq!(1, leader_hits.load(Ordering::SeqCst));

    // The redirected leader is cached for the next claim.
    assert!(
        client
            .claim_outbox(5, 1_100, 500, 16, &[1])
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(2, leader_hits.load(Ordering::SeqCst));

    leader_task.abort();
    follower_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leader_only_order_read_follows_the_redirect() {
    let leader_hits = Arc::new(AtomicU32::new(0));
    let (leader_addr, leader_task) = serve(Leader {
        hits: leader_hits.clone(),
        account_hits: Arc::new(AtomicU32::new(0)),
    })
    .await;
    let (follower_addr, follower_task) = serve(Follower {
        leader: leader_addr.to_string(),
        hits: Arc::new(AtomicU32::new(0)),
    })
    .await;

    let client = LedgerClient::connect_uri(&follower_addr.to_string())
        .await
        .unwrap();
    let view = client.order_shared_leader(7).await.unwrap();
    assert!(view.is_none());
    assert_eq!(1, leader_hits.load(Ordering::SeqCst));

    leader_task.abort();
    follower_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_orders_follows_the_leader_redirect() {
    let leader_hits = Arc::new(AtomicU32::new(0));
    let (leader_addr, leader_task) = serve(Leader {
        hits: leader_hits.clone(),
        account_hits: Arc::new(AtomicU32::new(0)),
    })
    .await;
    let (follower_addr, follower_task) = serve(Follower {
        leader: leader_addr.to_string(),
        hits: Arc::new(AtomicU32::new(0)),
    })
    .await;

    let client = LedgerClient::connect_uri(&follower_addr.to_string())
        .await
        .unwrap();
    let (orders, seq) = client.list_orders(1, false, 0, 0).await.unwrap();
    assert!(orders.is_empty());
    assert_eq!(7, seq);
    assert_eq!(1, leader_hits.load(Ordering::SeqCst));

    leader_task.abort();
    follower_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn account_min_seq_follows_the_leader_redirect() {
    let leader_hits = Arc::new(AtomicU32::new(0));
    let account_hits = Arc::new(AtomicU32::new(0));
    let (leader_addr, leader_task) = serve(Leader {
        hits: leader_hits,
        account_hits: account_hits.clone(),
    })
    .await;
    let (follower_addr, follower_task) = serve(Follower {
        leader: leader_addr.to_string(),
        hits: Arc::new(AtomicU32::new(0)),
    })
    .await;

    let client = LedgerClient::connect_uri(&follower_addr.to_string())
        .await
        .unwrap();
    let view = client.account_with_min_seq(1, 1, 7).await.unwrap();
    assert_eq!(7, view.seq);
    assert_eq!(Fixed::from_units(10), view.available);
    assert_eq!(1, account_hits.load(Ordering::SeqCst));

    leader_task.abort();
    follower_task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn list_grid_transfers_follows_the_leader_redirect() {
    let leader_hits = Arc::new(AtomicU32::new(0));
    let (leader_addr, leader_task) = serve(Leader {
        hits: leader_hits.clone(),
        account_hits: Arc::new(AtomicU32::new(0)),
    })
    .await;
    let (follower_addr, follower_task) = serve(Follower {
        leader: leader_addr.to_string(),
        hits: Arc::new(AtomicU32::new(0)),
    })
    .await;

    let client = LedgerClient::connect_uri(&follower_addr.to_string())
        .await
        .unwrap();
    let rows = client.list_grid_transfers_shared(7, 1).await.unwrap();
    assert!(rows.is_empty());
    assert_eq!(1, leader_hits.load(Ordering::SeqCst));

    leader_task.abort();
    follower_task.abort();
}
