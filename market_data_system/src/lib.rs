//! A separate market-data system: consume the engine's deterministic feed and
//! serve Binance-style WebSocket streams.
//!
//! The production design (`docs/MARKET_DATA_WEBSOCKET.md`) ingests Aeron
//! multicast. This reference implementation uses the engine's
//! `--market-data-log` JSONL feed as its demo transport; [`source::FrameSource`]
//! is the seam where an Aeron subscriber plugs in.

#![recursion_limit = "256"]

#[cfg(feature = "aeron")]
pub mod aeron_source;
pub mod archive;
pub mod config;
pub mod discovery;
pub mod discovery_k8s;
pub mod feed;
pub mod history;
pub mod mark_source;
pub mod nats_source;
pub mod options_lifecycle;
pub mod options_mark;
pub mod protocol;
pub mod server;
pub mod session;
pub mod source;
pub mod task;

#[cfg(feature = "aeron")]
pub use aeron_source::AeronSource;
#[cfg(feature = "aeron")]
pub use aeron_source::aeron_source;
#[cfg(feature = "aeron")]
pub use aeron_source::aeron_source_with_requester;
pub use archive::archive_path;
pub use archive::archive_source;
pub use config::AeronSpec;
pub use config::Config;
pub use config::FeedProfile;
pub use config::NatsSpec;
pub use config::SymbolSpec;
pub use discovery::DiscoveredSource;
pub use discovery::DiscoveryConfig;
pub use discovery::DiscoverySourceFactory;
pub use discovery::K8sDiscoveryConfig;
pub use discovery::RegistrationDoc;
pub use discovery::RegistrationMeta;
pub use discovery::SymbolAdmin;
pub use discovery::SymbolState;
pub use nats_source::NatsSource;
pub use nats_source::nats_source;
pub use server::RunningService;
pub use server::start;
pub use server::start_with_snapshot_requesters;
pub use source::BoxedSource;
pub use source::FrameSource;
pub use source::SnapshotRequester;
pub use source::channel_source;
pub use source::jsonl_source;
