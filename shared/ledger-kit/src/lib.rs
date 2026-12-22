//! Product-generic ledger infrastructure shared by the spot, perpetual and
//! options ledgers.
//!
//! The crate is deliberately independent of the matching engine, the ledger
//! state machines and the product command/response enums. Each ledger keeps
//! its own wire version, schema, snapshots and release train; this crate owns
//! only the mechanisms that are identical between them:
//!
//! - [`wire`]: the version-byte + postcard framing helper and pooled wire
//!   buffer path;
//! - [`runtime`]: optional dedicated Tokio runtime for OpenRaft core/apply;
//! - [`network`]: the no-op single-node Raft network;
//! - [`raft_grpc`]: the Raft gRPC transport, channel profiles, stream-append,
//!   snapshot chunking/staging and tonic service, generic over each product's
//!   generated protobuf package (which keeps its existing package/service
//!   name);
//! - [`grpc_client`]: shared tonic endpoint profile (timeouts, HTTP/2 keepalive
//!   and TCP keepalive) for ledger API, engine API and worker clients;
//! - [`submit`]: concurrent submit coalescing and group commit, parameterised
//!   by the product's command/response batch hooks;
//! - [`api`]: leader-address derivation and `not leader` redirect metadata;
//! - [`bridge`]: the collateral-bridge worker state machine, parameterised by
//!   the product client and the spot-ledger client.

pub mod api;
pub mod bootstrap;
pub mod bridge;
pub mod bridge_cli;
pub mod grpc_client;
pub mod network;
pub mod raft_grpc;
pub mod runtime;
pub mod submit;
pub mod wire;
