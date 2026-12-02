//! The trusted-service gRPC application API used by the order system and clearing.

use openraft::async_runtime::WatchReceiver;
use openraft::type_config::TypeConfigExt;
use tonic::transport::Endpoint;

use matchengine_raft::StorageConfig;
use matchengine_raft::build_match_engine_node;
use matchengine_raft::default_raft_config;
use matchengine_raft::network::api::EventsStatus;
use matchengine_raft::network::grpc::app::decode_engine_write_result;
use matchengine_raft::network::grpc::decode_event_page;
use matchengine_raft::network::grpc::pb::Empty;
use matchengine_raft::network::grpc::pb::EventsQuery;
use matchengine_raft::network::grpc::pb::ReadCommand;
use matchengine_raft::network::grpc::pb::WriteCommand;
use matchengine_raft::network::grpc::pb::match_engine_api_client::MatchEngineApiClient;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::order_book::Order;
use matchengine_raft::order_book::OrderSide;
use matchengine_raft::order_book::SymbolConfig;
use matchengine_raft::store::MatchEngineRequest;

use crate::common::TempDir;
use crate::common::TestAddr;
use crate::common::raft_url;

const ADDR: TestAddr = TestAddr::new(21980);

fn encode<T: serde::Serialize>(value: &T) -> Vec<u8> {
    postcard::to_allocvec(value).unwrap()
}

async fn wait_for_leader(node: &matchengine_raft::MatchEngineNode) {
    for _ in 0..200 {
        if node.raft.metrics().borrow_watched().current_leader == Some(1) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("engine did not elect itself");
}

#[test]
fn grpc_app_api_writes_reads_events_and_reports_status() {
    matchengine_raft::MatchEngineTypeConfig::run(async {
        let temp = TempDir::new("grpc-app");
        let node = build_match_engine_node(
            1,
            ADDR.to_string(),
            default_raft_config(),
            StorageConfig::new(temp.path()).with_instance_prefix("grpc-app"),
        )
        .await
        .unwrap();
        node.raft
            .initialize(std::collections::BTreeMap::from([(
                1,
                openraft::BasicNode::new(ADDR.to_string()),
            )]))
            .await
            .unwrap();
        wait_for_leader(&node).await;

        let channel = Endpoint::from_shared(raft_url(21980))
            .unwrap()
            .connect()
            .await
            .unwrap();
        let mut client = MatchEngineApiClient::new(channel);

        let status = client.node_status(Empty {}).await.unwrap().into_inner();
        assert_eq!(status.id, 1);
        assert_eq!(status.leader_id, Some(1));
        assert!(status.ready);

        let config = SymbolConfig::new(1, 2, 4).unwrap();
        let configured = client
            .write(WriteCommand {
                request: encode(&MatchEngineRequest::ConfigureSymbol { config }),
            })
            .await
            .unwrap()
            .into_inner();
        let configured = decode_engine_write_result(&configured.response).unwrap();
        assert!(configured.response.error.is_none());

        let mut order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            0,
        );
        order.symbol_id = 1;
        let placed = client
            .write(WriteCommand {
                request: encode(&MatchEngineRequest::Place {
                    order,
                    client_order_id: Some("grpc-app-1".to_string()),
                }),
            })
            .await
            .unwrap()
            .into_inner();
        let placed = decode_engine_write_result(&placed.response).unwrap();
        assert_eq!(placed.log_index, 3);
        assert_eq!(placed.response.sequence, Some(0));
        assert_eq!(placed.response.events.len(), 1);

        let read = client
            .read(ReadCommand {
                key: "orderbook_sequence".to_string(),
                min_applied_index: None,
            })
            .await
            .unwrap()
            .into_inner();
        assert_eq!(read.value, "1");

        let events = client
            .events(EventsQuery {
                after_log_index: None,
                after_ordinal: None,
                limit: Some(10),
                wait_ms: None,
            })
            .await
            .unwrap()
            .into_inner();
        let events = decode_event_page(&events.payload).unwrap();
        assert_eq!(events.events.len(), 1);
        assert_eq!(events.events[0].order_sequence, 0);

        let events_status = client.events_status(Empty {}).await.unwrap().into_inner();
        let events_status: EventsStatus = postcard::from_bytes(&events_status.payload).unwrap();
        assert_eq!(events_status.retained_events, 1);

        let status = client.node_status(Empty {}).await.unwrap().into_inner();
        assert_eq!(status.last_log_index, 3);
        assert_eq!(status.last_applied_index, 3);

        node.shutdown().await.unwrap();
    });
}

#[test]
fn grpc_write_uses_the_same_edge_validation_and_leader_error() {
    matchengine_raft::MatchEngineTypeConfig::run(async {
        let temp = TempDir::new("grpc-app-invalid");
        let node = build_match_engine_node(
            1,
            TestAddr::new(21981).to_string(),
            default_raft_config(),
            StorageConfig::new(temp.path()).with_instance_prefix("grpc-app-invalid"),
        )
        .await
        .unwrap();
        node.raft
            .initialize(std::collections::BTreeMap::from([(
                1,
                openraft::BasicNode::new(TestAddr::new(21981).to_string()),
            )]))
            .await
            .unwrap();
        wait_for_leader(&node).await;

        let channel = Endpoint::from_shared(raft_url(21981))
            .unwrap()
            .connect()
            .await
            .unwrap();
        let mut client = MatchEngineApiClient::new(channel);

        let mut order = Order::new(
            OrderSide::Buy,
            Fixed::from_units(100),
            Fixed::from_units(1),
            0,
        );
        order.symbol_id = 1;
        let error = client
            .write(WriteCommand {
                request: encode(&MatchEngineRequest::Place {
                    order,
                    client_order_id: Some("bad key!".to_string()),
                }),
            })
            .await
            .unwrap_err();
        assert_eq!(error.code(), tonic::Code::InvalidArgument);

        let error = client
            .read(ReadCommand {
                key: "x".repeat(129),
                min_applied_index: None,
            })
            .await
            .unwrap_err();
        assert_eq!(error.code(), tonic::Code::InvalidArgument);

        node.shutdown().await.unwrap();
    });
}
