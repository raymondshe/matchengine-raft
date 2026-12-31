#![recursion_limit = "256"]

mod api;
mod delivery_api;
mod delivery_flow;
mod eapi;
mod engine_grpc;
mod error;
mod event_hub;
mod exchange_api;
mod freeze;
mod grid;
mod grid_api;
mod grid_stream;
mod grpc_runtime;
mod health;
mod history_projection;
mod ledger_flow;
mod load_shed;
mod market_data_api;
mod market_hours;
mod metrics;
mod options_api;
mod options_flow;
mod options_private;
mod perp_flow;
mod poll;
mod private_assets;
mod private_events;
mod private_limits;
mod private_stream;
mod rate_limit;
mod routing;
mod shared_kv;
mod state;
mod user_data;

#[cfg(test)]
mod error_contract_test;
#[cfg(test)]
mod ledger_order_entry_test;
#[cfg(test)]
mod market_data_contract_test;
#[cfg(test)]
mod options_order_entry_test;
#[cfg(test)]
mod perp_order_entry_test;

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use actix_web::App;
use actix_web::HttpServer;
use actix_web::middleware::Logger;
use actix_web::middleware::from_fn;
use actix_web::web;
use clap::Parser;

use crate::freeze::Product;
use crate::state::DEFAULT_ORDER_WAIT_MS;
use crate::state::OrderEntryMode;
use crate::state::TargetSpec;
use crate::state::TargetsFile;

/// Standalone order system BFF for running matchengine-raft nodes.
#[derive(Parser, Debug)]
#[command(about = "Order system BFF for running matchengine-raft nodes")]
struct Opt {
    /// Address for the BFF API.
    #[arg(long, default_value = "127.0.0.1:24300")]
    addr: String,

    /// Actix worker threads. 0 keeps the actix default (host CPU count); on a
    /// CPU-limited pod pin this to the limit to avoid oversubscription.
    #[arg(long, env = "ORDER_SYSTEM_WORKERS", default_value_t = 0)]
    workers: usize,

    /// Dedicated health/readiness listener (for example `0.0.0.0:24301`).
    /// Serves `/health` and `/ready` from an isolated thread so kubelet probes
    /// never wait behind API handlers, event hubs or target reloads. When
    /// unset the main listener still serves both probes.
    #[arg(long, env = "ORDER_HEALTH_ADDR")]
    health_addr: Option<String>,

    /// Main HTTP listener TCP backlog.
    #[arg(long, env = "ORDER_BACKLOG", default_value_t = 4096)]
    backlog: u32,

    /// Maximum concurrent non-probe requests before shedding with a retryable
    /// `503 overloaded`; `/health`, `/ready` and `/metrics` are exempt. `0`
    /// disables shedding.
    #[arg(
        long,
        env = "ORDER_MAX_INFLIGHT_REQUESTS",
        default_value_t = load_shed::DEFAULT_MAX_INFLIGHT_REQUESTS
    )]
    max_inflight_requests: usize,

    /// JSON file with one target per engine/symbol. When omitted, the legacy
    /// --engine/--perp-engine flags build `spot` and `perpetual` targets.
    #[arg(long, env = "ORDER_TARGETS")]
    targets: Option<PathBuf>,

    /// Dynamic options target file rendered by the control plane. Merged with
    /// `--targets` by target id and reloaded on a content hash, so a new daily
    /// date does not roll the BFF.
    #[arg(long, env = "ORDER_OPTIONS_TARGETS")]
    options_targets: Option<PathBuf>,

    /// Dynamic delivery target file rendered by the control plane. Merged
    /// with `--targets` and `--options-targets` by target id and reloaded on
    /// a content hash, so listing/retiring delivery contracts does not roll
    /// the BFF.
    #[arg(long, env = "ORDER_DELIVERY_TARGETS")]
    delivery_targets: Option<PathBuf>,

    /// Dynamic target-file poll interval.
    #[arg(long, default_value_t = 5_000)]
    targets_reload_ms: u64,

    /// HTTP address of the running engine node that serves the Spot orderbook.
    #[arg(long, default_value = "127.0.0.1:24301")]
    engine: String,

    /// Raft node id of the engine at --engine.
    #[arg(long, default_value_t = 1)]
    engine_id: u64,

    /// HTTP address of a separate engine node that serves the Perpetual
    /// orderbook. Omit it to run a Spot-only desk with Perpetual disabled.
    #[arg(long)]
    perp_engine: Option<String>,

    /// Raft node id of the engine at --perp-engine.
    #[arg(long, default_value_t = 1)]
    perp_engine_id: u64,

    /// Spot ledger API address (`host:port` or an `http://` URI). When set,
    /// spot orders reserve funds before the engine write; only the legacy spot
    /// target uses this flag.
    #[arg(long, env = "LEDGER_ADDR")]
    ledger_addr: Option<String>,

    /// Perp ledger API address for the legacy perpetual target. A single BFF
    /// can serve the spot and perp ledgers at the same time.
    #[arg(long, env = "PERP_LEDGER_ADDR")]
    perp_ledger_addr: Option<String>,

    /// Replicated perp instrument id for the legacy perpetual target.
    #[arg(long, default_value_t = 1)]
    perp_instrument: u32,

    /// Perp-ledger engine target id for the legacy perpetual target.
    #[arg(long)]
    perp_target: Option<u64>,

    /// Index/mark service address for the legacy perpetual target
    /// (`host:port` or an `http://` URI). When set, risk-increasing perp
    /// placements read the live mark and enforce freshness and the instrument
    /// price band before any ledger or engine write.
    #[arg(long, env = "PERP_MARK_ADDR")]
    perp_mark_addr: Option<String>,

    /// HTTP address of an engine serving one options contract. When set, an
    /// options target is added to the desk.
    #[arg(long, env = "OPTIONS_ENGINE")]
    options_engine: Option<String>,

    /// Raft node id of the options engine.
    #[arg(long, default_value_t = 1)]
    options_engine_id: u64,

    /// Options-ledger API address (`host:port` or an `http://` URI).
    #[arg(long, env = "OPTIONS_LEDGER_ADDR")]
    options_ledger_addr: Option<String>,

    /// Replicated option contract id served by the options engine.
    #[arg(long, default_value_t = 1)]
    options_contract: u32,

    /// Options-ledger engine target id. Defaults to the hash of the target id.
    #[arg(long)]
    options_target: Option<u64>,

    /// Off-ledger `options-pricer` address for the chain/mark/index view.
    #[arg(long, env = "OPTIONS_PRICER_ADDR")]
    options_pricer_addr: Option<String>,

    /// Options underlying (`QQQ`, `QQQUSD` or `btc/usdt`).
    #[arg(long, default_value = "QQQ")]
    options_underlying: String,

    /// Optional market-data-service address used for `/eapi/v1/klines`.
    #[arg(long, env = "OPTIONS_MARKET_DATA")]
    options_market_data: Option<String>,

    /// Binance-compatible API key entries `user=secret[:mm]`. Repeat the flag
    /// for multiple users. Private `/eapi/v1` routes require one unless
    /// `--options-api-allow-user-id` is set.
    #[arg(long = "options-api-key", action = clap::ArgAction::Append)]
    options_api_key: Vec<String>,

    /// Demo-only fallback: accept a raw `userId` parameter on private
    /// `/eapi/v1` routes when no API key is supplied.
    #[arg(long)]
    options_api_allow_user_id: bool,

    /// Per-minute request-weight budget for `/eapi/v1`.
    #[arg(long, default_value_t = 2_400)]
    options_api_max_weight: u64,

    /// Maximum concurrent options private WebSocket connections per replica.
    #[arg(long, default_value_t = 8192)]
    options_ws_max_connections: usize,

    /// Maximum concurrent desk private WebSocket connections per replica.
    #[arg(
        long,
        default_value_t = private_limits::DEFAULT_PRIVATE_MAX_CONNECTIONS
    )]
    private_ws_max_connections: usize,

    /// Maximum concurrent private WebSocket connections per user (desk and options).
    #[arg(
        long,
        default_value_t = private_limits::DEFAULT_PRIVATE_MAX_CONNECTIONS_PER_USER
    )]
    private_ws_max_connections_per_user: usize,

    /// NATS URL for the shared listen-key bucket. Without it the BFF keeps
    /// process-local keys (single-replica fallback).
    #[arg(long, env = "NATS_URL")]
    nats_url: Option<String>,

    /// NATS JetStream KV bucket for shared options listen keys. The bucket is
    /// created with a 60-minute max age; every put resets the key age.
    #[arg(long, default_value = "options-listenkeys")]
    options_listen_key_bucket: String,

    /// Fail startup unless the shared NATS listen-key store is configured and
    /// reachable. Required for multi-replica deployments so a pod never mints
    /// process-local keys that other replicas cannot validate.
    #[arg(
        long,
        env = "ORDER_REQUIRE_SHARED_LISTEN_KEYS",
        default_value_t = false
    )]
    require_shared_listen_keys: bool,

    /// Graceful HTTP shutdown timeout in milliseconds after drain. Keep this
    /// below the pod termination grace period (preStop is separate).
    #[arg(long, env = "ORDER_SHUTDOWN_TIMEOUT_MS", default_value_t = 15_000)]
    shutdown_timeout_ms: u64,

    /// Window in milliseconds after SIGTERM during which the process keeps
    /// accepting connections while `/ready` reports 503 and non-probe requests
    /// receive a retryable `503 draining` before Actix stops accepting.
    #[arg(long, env = "ORDER_DRAIN_DELAY_MS", default_value_t = 1_000)]
    drain_delay_ms: u64,

    /// Stable ledger target id for the legacy spot target.
    #[arg(long, env = "LEDGER_TARGET")]
    ledger_target: Option<u64>,

    /// Mutation path for ledger-enforced targets: `auto` (ledger when the
    /// target has a ledger address), `ledger` (single-writer dispatcher), or
    /// `inline` (migration fallback that writes the engine from the BFF).
    #[arg(long, env = "ORDER_ENTRY_MODE", default_value = "auto")]
    order_entry: String,

    /// How long the BFF waits for the ledger dispatcher to bind a mutation
    /// before returning `202` with the intent status URL. `0` returns as soon
    /// as the durable intent exists: placement ends at the reservation, and
    /// the dispatcher's engine write is execution.
    #[arg(long, env = "ORDER_WAIT_MS", default_value_t = DEFAULT_ORDER_WAIT_MS)]
    order_wait_ms: u64,

    /// PostgreSQL projection URL used for spot/perp order and trade history.
    /// When unset the history routes fall back to the retained ledger/engine
    /// windows. Credentials belong in a mounted Secret, not the target file.
    #[arg(long, env = "PROJECTION_DATABASE_URL")]
    projection_database_url: Option<String>,
}

fn read_targets_file(path: &std::path::Path, flag: &str) -> anyhow::Result<(u64, TargetsFile)> {
    let bytes = fs::read(path)
        .map_err(|error| anyhow::anyhow!("read {flag} {}: {error}", path.display()))?;
    let hash = u64::from_le_bytes(
        blake3::hash(&bytes).as_bytes()[..8]
            .try_into()
            .expect("8-byte hash"),
    );
    let file = serde_json::from_slice::<TargetsFile>(&bytes)
        .map_err(|error| anyhow::anyhow!("parse {flag} {}: {error}", path.display()))?;
    Ok((hash, file))
}

fn read_targets_candidate(
    path: &std::path::Path,
) -> std::io::Result<(u64, Result<TargetsFile, String>)> {
    let bytes = fs::read(path)?;
    let hash = u64::from_le_bytes(
        blake3::hash(&bytes).as_bytes()[..8]
            .try_into()
            .expect("8-byte hash"),
    );
    Ok((
        hash,
        serde_json::from_slice::<TargetsFile>(&bytes).map_err(|error| error.to_string()),
    ))
}

fn merge_dynamic_targets(
    targets: &mut Vec<TargetSpec>,
    dynamic: &[TargetSpec],
    flag: &str,
) -> anyhow::Result<()> {
    for target in dynamic {
        if targets.iter().any(|existing| existing.id == target.id) {
            anyhow::bail!(
                "duplicate target id {} across --targets and {flag}",
                target.id
            );
        }
        targets.push(target.clone());
    }
    Ok(())
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    env_logger::init_from_env(env_logger::Env::default().default_filter_or("info,actix_web=warn"));
    let opt = Opt::parse();

    if let Some(perp_engine) = &opt.perp_engine
        && *perp_engine == opt.engine
    {
        anyhow::bail!(
            "--perp-engine must differ from --engine: Spot and Perpetual each need their own engine and orderbook"
        );
    }

    if opt.ledger_target.is_some() && opt.ledger_addr.is_none() {
        anyhow::bail!("--ledger-target requires --ledger-addr");
    }
    let order_entry = match opt.order_entry.as_str() {
        "auto" => OrderEntryMode::Auto,
        "inline" => OrderEntryMode::Inline,
        "ledger" => OrderEntryMode::Ledger,
        other => anyhow::bail!("invalid --order-entry {other}; expected auto, inline or ledger"),
    };
    if !(0..=300_000).contains(&opt.order_wait_ms) {
        anyhow::bail!("--order-wait-ms must be 0..=300000 (0 returns after the intent)");
    }
    if !(100..=60_000).contains(&opt.shutdown_timeout_ms) {
        anyhow::bail!("--shutdown-timeout-ms must be 100..=60000");
    }
    if opt.drain_delay_ms > 5_000 {
        anyhow::bail!("--drain-delay-ms must be 0..=5000");
    }
    let shutdown_secs = opt.shutdown_timeout_ms.div_ceil(1_000);
    let drain_delay = Duration::from_millis(opt.drain_delay_ms);
    let mut targets = if let Some(path) = &opt.targets {
        if opt.ledger_addr.is_some() || opt.ledger_target.is_some() {
            anyhow::bail!(
                "--ledger-addr/--ledger-target apply to the legacy --engine target; use ledgerAddr/ledgerTarget inside --targets"
            );
        }
        let raw = fs::read_to_string(path)
            .map_err(|error| anyhow::anyhow!("read --targets {}: {error}", path.display()))?;
        serde_json::from_str::<TargetsFile>(&raw)
            .map_err(|error| anyhow::anyhow!("parse --targets {}: {error}", path.display()))?
            .targets
    } else {
        let mut targets = vec![TargetSpec {
            id: "spot".to_string(),
            label: "Spot".to_string(),
            engine: opt.engine.clone(),
            engine_id: opt.engine_id,
            product: Product::Spot,
            phase: String::new(),
            chain_revision: 0,
            group: String::new(),
            engine_members: Vec::new(),
            ledger_addr: opt.ledger_addr.clone(),
            ledger_target: opt.ledger_target,
            order_entry: None,
            perp_ledger_addr: None,
            perp_instrument: None,
            perp_target: None,
            perp_mark_addr: None,
            delivery_ledger_addr: None,
            delivery_ledger_shards: Vec::new(),
            delivery_contract: None,
            delivery_target: None,
            delivery_mark_addr: None,
            delivery_expiry_ts: None,
            delivery_last_trade_ts: None,
            delivery_settlement_ts: None,
            delivery_contract_type: None,
            delivery_display_alias: None,
            delivery_multiplier: None,
            options_ledger_addr: None,
            options_contract: None,
            options_target: None,
            options_pricer_addr: None,
            market_data_addr: None,
            market_data_symbol: None,
            options_underlying: None,
            options_expiry_ts: None,
            options_strike: None,
            options_right: None,
            options_multiplier: None,
            options_last_trade_ts: None,
            options_settlement_ts: None,
            options_cutoff_time: None,
            price_decimals: None,
            price_tick: None,
            quantity_decimals: None,
            quantity_step: None,
            quote_decimals: None,
            ledger_shards: Vec::new(),
            perp_ledger_shards: Vec::new(),
            projection_stream: None,
            perp_projection_stream: None,

            market_hours: None,
        }];
        if let Some(engine) = opt.perp_engine.clone() {
            targets.push(TargetSpec {
                id: "perpetual".to_string(),
                label: "Perpetual".to_string(),
                engine,
                engine_id: opt.perp_engine_id,
                product: Product::Perpetual,
                phase: String::new(),
                chain_revision: 0,
                group: String::new(),
                engine_members: Vec::new(),
                ledger_addr: None,
                ledger_target: None,
                order_entry: None,
                perp_ledger_addr: opt.perp_ledger_addr.clone(),
                perp_instrument: Some(opt.perp_instrument),
                perp_target: opt.perp_target.or(opt.ledger_target),
                perp_mark_addr: opt.perp_mark_addr.clone(),
                delivery_ledger_addr: None,
                delivery_ledger_shards: Vec::new(),
                delivery_contract: None,
                delivery_target: None,
                delivery_mark_addr: None,
                delivery_expiry_ts: None,
                delivery_last_trade_ts: None,
                delivery_settlement_ts: None,
                delivery_contract_type: None,
                delivery_display_alias: None,
                delivery_multiplier: None,
                options_ledger_addr: None,
                options_contract: None,
                options_target: None,
                options_pricer_addr: None,
                market_data_addr: None,
                market_data_symbol: None,
                options_underlying: None,
                options_expiry_ts: None,
                options_strike: None,
                options_right: None,
                options_multiplier: None,
                options_last_trade_ts: None,
                options_settlement_ts: None,
                options_cutoff_time: None,
                price_decimals: None,
                price_tick: None,
                quantity_decimals: None,
                quantity_step: None,
                quote_decimals: None,
                ledger_shards: Vec::new(),
                perp_ledger_shards: Vec::new(),
                projection_stream: None,
                perp_projection_stream: None,

                market_hours: None,
            });
        }
        if let Some(engine) = opt.options_engine.clone() {
            targets.push(TargetSpec {
                id: "options".to_string(),
                label: format!("{} Options", opt.options_underlying),
                engine,
                engine_id: opt.options_engine_id,
                product: Product::Options,
                phase: String::new(),
                chain_revision: 0,
                group: String::new(),
                engine_members: Vec::new(),
                ledger_addr: None,
                ledger_target: None,
                order_entry: None,
                perp_ledger_addr: None,
                perp_instrument: None,
                perp_target: None,
                perp_mark_addr: None,
                delivery_ledger_addr: None,
                delivery_ledger_shards: Vec::new(),
                delivery_contract: None,
                delivery_target: None,
                delivery_mark_addr: None,
                delivery_expiry_ts: None,
                delivery_last_trade_ts: None,
                delivery_settlement_ts: None,
                delivery_contract_type: None,
                delivery_display_alias: None,
                delivery_multiplier: None,
                options_ledger_addr: opt.options_ledger_addr.clone(),
                options_contract: Some(opt.options_contract),
                options_target: opt.options_target,
                options_pricer_addr: opt.options_pricer_addr.clone(),
                market_data_addr: opt.options_market_data.clone(),
                market_data_symbol: None,
                options_underlying: Some(opt.options_underlying.clone()),
                options_expiry_ts: None,
                options_strike: None,
                options_right: None,
                options_multiplier: None,
                options_last_trade_ts: None,
                options_settlement_ts: None,
                options_cutoff_time: None,
                price_decimals: None,
                price_tick: None,
                quantity_decimals: None,
                quantity_step: None,
                quote_decimals: None,
                ledger_shards: Vec::new(),
                perp_ledger_shards: Vec::new(),
                projection_stream: None,
                perp_projection_stream: None,

                market_hours: None,
            });
        }
        targets
    };
    let static_targets = targets.clone();
    let options_file = if let Some(path) = &opt.options_targets {
        let (hash, file) = read_targets_file(path, "--options-targets")?;
        merge_dynamic_targets(&mut targets, &file.targets, "--options-targets")?;
        Some((hash, file))
    } else {
        None
    };
    let delivery_file = if let Some(path) = &opt.delivery_targets {
        let (hash, file) = read_targets_file(path, "--delivery-targets")?;
        merge_dynamic_targets(&mut targets, &file.targets, "--delivery-targets")?;
        Some((hash, file))
    } else {
        None
    };
    if targets.is_empty() {
        anyhow::bail!("at least one --targets entry is required");
    }
    let mut seen = std::collections::BTreeSet::new();
    for target in &targets {
        if target.id.trim().is_empty() || !seen.insert(target.id.clone()) {
            anyhow::bail!("each target needs a non-empty unique id");
        }
        if target.engine.trim().is_empty() {
            anyhow::bail!("target {} needs a non-empty engine address", target.id);
        }
        if let Err(message) = crate::state::validate_delivery_target(target) {
            anyhow::bail!(message);
        }
        if let Err(message) =
            crate::market_hours::MarketCalendar::from_option(target.market_hours.clone())
        {
            anyhow::bail!("target {} invalid marketHours: {message}", target.id);
        }
        if target.product == crate::freeze::Product::Spot && target.perp_ledger_addr.is_some() {
            anyhow::bail!("target {} sets perpLedgerAddr on a spot target", target.id);
        }
        if target.product == crate::freeze::Product::Perpetual && target.ledger_addr.is_some() {
            anyhow::bail!(
                "target {} sets spot ledgerAddr on a perpetual target",
                target.id
            );
        }
        if target
            .perp_ledger_addr
            .as_deref()
            .is_some_and(|addr| addr.trim().is_empty())
        {
            anyhow::bail!("target {} has an empty perpLedgerAddr", target.id);
        }
        if target
            .perp_mark_addr
            .as_deref()
            .is_some_and(|addr| addr.trim().is_empty())
        {
            anyhow::bail!("target {} has an empty perpMarkAddr", target.id);
        }
        if target.perp_mark_addr.is_some() && target.product != crate::freeze::Product::Perpetual {
            anyhow::bail!("target {} sets perpMarkAddr on a spot target", target.id);
        }
        if target.product == crate::freeze::Product::Options {
            if target
                .options_ledger_addr
                .as_deref()
                .is_none_or(|addr| addr.trim().is_empty())
            {
                anyhow::bail!(
                    "options target {} needs a non-empty optionsLedgerAddr",
                    target.id
                );
            }
            if target.options_contract.unwrap_or(0) == 0 {
                anyhow::bail!(
                    "options target {} needs a positive optionsContract",
                    target.id
                );
            }
            if target.ledger_addr.is_some()
                || target.perp_ledger_addr.is_some()
                || target.perp_mark_addr.is_some()
            {
                anyhow::bail!(
                    "options target {} must not set spot/perp ledger fields",
                    target.id
                );
            }
        } else if target.options_ledger_addr.is_some()
            || target.options_contract.is_some()
            || target.options_pricer_addr.is_some()
            || target.market_data_addr.is_some()
        {
            anyhow::bail!(
                "target {} sets options fields on a non-options target",
                target.id
            );
        }
    }
    // Multi-replica shared stores (rate-limit counters and per-user private
    // socket leases). When NATS was configured but a bucket cannot be opened
    // we install an unavailable shared backend so requests keep the
    // per-replica safety caps and expose the degradation through metrics
    // instead of silently looking healthy.
    let mut shared_socket_kv: Option<shared_kv::SharedKv> = None;
    if let Some(url) = &opt.nats_url {
        let client = match shared_kv::SharedKv::connect_nats(url).await {
            Ok(client) => Some(client),
            Err(error) => {
                eprintln!(
                    "order system: NATS unavailable for shared stores ({error}); using per-replica safety caps"
                );
                None
            }
        };
        let rate_bucket = format!("{}-ratelimit", opt.options_listen_key_bucket.trim());
        let rate_kv = match &client {
            Some(client) => match shared_kv::SharedKv::open_bucket(
                client,
                &rate_bucket,
                rate_limit::SHARED_RATE_BUCKET_MAX_AGE,
            )
            .await
            {
                Ok(kv) => {
                    println!(
                        "order system: shared rate-limit counters in NATS bucket {rate_bucket}"
                    );
                    kv
                }
                Err(error) => {
                    eprintln!(
                        "order system: NATS rate-limit bucket unavailable ({error}); using per-replica safety cap"
                    );
                    shared_kv::SharedKv::Unavailable
                }
            },
            None => shared_kv::SharedKv::Unavailable,
        };
        let _ =
            rate_limit::configure_shared_store(Arc::new(rate_limit::SharedRateStore::new(rate_kv)));
        let socket_bucket = format!("{}-sockets", opt.options_listen_key_bucket.trim());
        shared_socket_kv = Some(match &client {
            Some(client) => match shared_kv::SharedKv::open_bucket(
                client,
                &socket_bucket,
                private_limits::SHARED_SOCKET_BUCKET_MAX_AGE,
            )
            .await
            {
                Ok(kv) => {
                    println!(
                        "order system: shared private-socket cap in NATS bucket {socket_bucket}"
                    );
                    kv
                }
                Err(error) => {
                    eprintln!(
                        "order system: NATS socket-cap bucket unavailable ({error}); using per-replica per-user cap"
                    );
                    shared_kv::SharedKv::Unavailable
                }
            },
            None => shared_kv::SharedKv::Unavailable,
        });
    }
    let history_projection = Arc::new(history_projection::ProjectionHistoryStore::new(
        opt.projection_database_url.clone(),
    ));
    if history_projection.is_enabled() {
        println!("order system: historical queries use PostgreSQL projection");
    }
    let app = Arc::new(
        state::DemoApp::new_with_config(
            targets,
            order_entry,
            Duration::from_millis(opt.order_wait_ms),
        )
        .with_history_projection(history_projection),
    );
    let phase_task = {
        let phase_app = app.clone();
        tokio::spawn(async move {
            phase_app.run_phase_refresher().await;
        })
    };
    let health_server = opt
        .health_addr
        .as_deref()
        .map(|addr| health::HealthServer::start(addr, app.health_state()))
        .transpose()?;
    if let Some(server) = &health_server {
        println!(
            "order system: isolated health listener http://{}/health /ready",
            server.local_addr()
        );
    }
    let reloader_task = if opt.options_targets.is_some() || opt.delivery_targets.is_some() {
        let app = app.clone();
        let static_targets = static_targets.clone();
        let reload_ms = opt.targets_reload_ms.clamp(500, 60_000);
        let options_path = opt.options_targets.clone();
        let delivery_path = opt.delivery_targets.clone();
        let mut options_hash = options_file.as_ref().map(|(hash, _)| *hash);
        let mut options_rev = options_file
            .as_ref()
            .map(|(_, file)| file.catalog_revision)
            .unwrap_or(0);
        let mut options_current = options_file
            .as_ref()
            .map(|(_, file)| file.targets.clone())
            .unwrap_or_default();
        let mut delivery_hash = delivery_file.as_ref().map(|(hash, _)| *hash);
        let mut delivery_rev = delivery_file
            .as_ref()
            .map(|(_, file)| file.catalog_revision)
            .unwrap_or(0);
        let mut delivery_current = delivery_file
            .as_ref()
            .map(|(_, file)| file.targets.clone())
            .unwrap_or_default();
        Some(tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_millis(reload_ms));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                let mut options_candidate: Option<(u64, Vec<TargetSpec>, u64)> = None;
                if let Some(path) = &options_path {
                    match read_targets_candidate(path) {
                        Ok((hash, Ok(file))) if options_hash != Some(hash) => {
                            options_candidate = Some((hash, file.targets, file.catalog_revision));
                        }
                        Ok((_hash, Ok(_))) => {}
                        Ok((hash, Err(error))) => {
                            options_hash = Some(hash);
                            eprintln!(
                                "order system: options target file {} rejected: {error}",
                                path.display()
                            );
                        }
                        Err(error) => {
                            eprintln!(
                                "order system: cannot read options targets {}: {error}",
                                path.display()
                            );
                        }
                    }
                }
                let mut delivery_candidate: Option<(u64, Vec<TargetSpec>, u64)> = None;
                if let Some(path) = &delivery_path {
                    match read_targets_candidate(path) {
                        Ok((hash, Ok(file))) if delivery_hash != Some(hash) => {
                            delivery_candidate = Some((hash, file.targets, file.catalog_revision));
                        }
                        Ok((_hash, Ok(_))) => {}
                        Ok((hash, Err(error))) => {
                            delivery_hash = Some(hash);
                            eprintln!(
                                "order system: delivery target file {} rejected: {error}",
                                path.display()
                            );
                        }
                        Err(error) => {
                            eprintln!(
                                "order system: cannot read delivery targets {}: {error}",
                                path.display()
                            );
                        }
                    }
                }
                if options_candidate.is_none() && delivery_candidate.is_none() {
                    continue;
                }
                let next_options = options_candidate
                    .as_ref()
                    .map(|(_, targets, _)| targets.clone())
                    .unwrap_or_else(|| options_current.clone());
                let next_options_rev = options_candidate
                    .as_ref()
                    .map(|(_, _, rev)| *rev)
                    .unwrap_or(options_rev);
                let next_delivery = delivery_candidate
                    .as_ref()
                    .map(|(_, targets, _)| targets.clone())
                    .unwrap_or_else(|| delivery_current.clone());
                let next_delivery_rev = delivery_candidate
                    .as_ref()
                    .map(|(_, _, rev)| *rev)
                    .unwrap_or(delivery_rev);
                let mut merged = static_targets.clone();
                let mut duplicate = None;
                for target in next_options.iter().chain(next_delivery.iter()) {
                    if merged.iter().any(|existing| existing.id == target.id) {
                        duplicate = Some(target.id.clone());
                        break;
                    }
                    merged.push(target.clone());
                }
                if let Some(id) = duplicate {
                    eprintln!(
                        "order system: dynamic target {id} duplicates another target; keeping the old targets"
                    );
                    if let Some((hash, _, _)) = options_candidate {
                        options_hash = Some(hash);
                    }
                    if let Some((hash, _, _)) = delivery_candidate {
                        delivery_hash = Some(hash);
                    }
                    continue;
                }
                let revision = next_options_rev.max(next_delivery_rev);
                match app.reload_targets_at(merged, revision) {
                    Ok(()) => {
                        if let Some((hash, targets, rev)) = options_candidate {
                            options_hash = Some(hash);
                            options_current = targets;
                            options_rev = rev;
                        }
                        if let Some((hash, targets, rev)) = delivery_candidate {
                            delivery_hash = Some(hash);
                            delivery_current = targets;
                            delivery_rev = rev;
                        }
                        println!(
                            "order system: reloaded {} targets (catalog revision {revision})",
                            app.backends().targets.len()
                        );
                    }
                    Err(error) => {
                        if let Some((hash, _, _)) = options_candidate {
                            options_hash = Some(hash);
                        }
                        if let Some((hash, _, _)) = delivery_candidate {
                            delivery_hash = Some(hash);
                        }
                        eprintln!("order system: target reload rejected: {error}");
                    }
                }
            }
        }))
    } else {
        None
    };
    let listen_keys = Arc::new(match &opt.nats_url {
        Some(url) => {
            match options_private::ListenKeyStore::connect_nats(url, &opt.options_listen_key_bucket)
                .await
            {
                Ok(store) => {
                    println!(
                        "options private stream: shared listen keys in NATS bucket {}",
                        opt.options_listen_key_bucket
                    );
                    store
                }
                Err(error) => {
                    if opt.require_shared_listen_keys {
                        anyhow::bail!("shared listen-key store required but unavailable: {error}");
                    }
                    eprintln!(
                        "options private stream: NATS listen-key bucket unavailable ({error}); using process-local keys"
                    );
                    options_private::ListenKeyStore::new()
                }
            }
        }
        None => {
            if opt.require_shared_listen_keys {
                anyhow::bail!("--require-shared-listen-keys requires --nats-url");
            }
            options_private::ListenKeyStore::new()
        }
    });
    listen_keys.spawn_revocation_watch();
    let user_data_state = web::Data::new(user_data::UserDataState::new(listen_keys.clone()));
    let api_state = eapi::OptionsApiState::new(&opt.options_api_key, opt.options_api_allow_user_id)
        .map_err(|error| anyhow::anyhow!(error))?
        .with_max_weight(opt.options_api_max_weight)
        .with_listen_keys(listen_keys.clone());
    let target_summary = app
        .backends()
        .targets
        .iter()
        .map(|target| {
            format!(
                "{}@{}[{}]",
                target.id,
                target.http_addr,
                target.order_entry.as_str()
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    // The engine may still be starting or uninitialized; the page polls until it
    // is ready and shows the connection error until then.
    let app = web::Data::from(app);
    let app_health = app.health_state();
    let limiter_arc = match shared_socket_kv {
        Some(kv) => private_limits::PrivateSocketLimiter::new_with_shared(
            opt.private_ws_max_connections,
            opt.private_ws_max_connections_per_user,
            kv,
        ),
        None => private_limits::PrivateSocketLimiter::new(
            opt.private_ws_max_connections,
            opt.private_ws_max_connections_per_user,
        ),
    };
    let private_limits = web::Data::from(limiter_arc.clone());
    // One shared asset poller for every `/api/v1/private/assets` and
    // `/api/v1/private/stream` socket. N idle tabs for the same account cost
    // one ledger read per adaptive interval, not N.
    let asset_hub_arc = private_assets::AssetHub::new(app.clone());
    let asset_hub: web::Data<private_assets::AssetHub> = web::Data::from(asset_hub_arc.clone());
    // One shared match-event watcher per target. N desk sockets do not each
    // run an engine `/events` long-poll; match events also wake the shared
    // asset poller immediately.
    let grid_stream_arc = grid_stream::GridStreamHub::new(app.clone());
    let grid_stream: web::Data<grid_stream::GridStreamHub> =
        web::Data::from(grid_stream_arc.clone());
    let event_hub_arc = event_hub::EventHub::new(app.clone(), Some(asset_hub_arc));
    event_hub_arc.set_grid_stream(grid_stream_arc);
    let event_hub: web::Data<event_hub::EventHub> = web::Data::from(event_hub_arc);
    let api_state = web::Data::new(api_state);
    let load_shed = web::Data::from(load_shed::LoadShed::new(opt.max_inflight_requests));
    // Lazy private ledger feed per BFF replica: started on the first admitted
    // options private socket, so an idle replica with no sockets holds no
    // ledger stream. The REST/poll paths are unchanged.
    let private_state = options_private::OptionsPrivateState::start(
        app.clone(),
        listen_keys.clone(),
        opt.options_ws_max_connections,
    )
    .await;

    let drain_health = app_health.clone();
    let drain_user_data = user_data_state.clone();
    let drain_private = private_state.clone();
    let drain_keys = listen_keys.clone();
    let builder = HttpServer::new(move || {
        App::new()
            .wrap(Logger::default())
            .wrap(from_fn(load_shed::drain_middleware))
            .wrap(from_fn(load_shed::load_shed_middleware))
            .app_data(web::Data::from(app_health.clone()))
            .app_data(load_shed.clone())
            .app_data(app.clone())
            .app_data(asset_hub.clone())
            .app_data(event_hub.clone())
            .app_data(grid_stream.clone())
            .app_data(private_limits.clone())
            .app_data(api_state.clone())
            .app_data(private_state.clone())
            .app_data(user_data_state.clone())
            .app_data(web::JsonConfig::default().limit(1024 * 1024))
            .app_data(web::PayloadConfig::new(1024 * 1024))
            .service(api::health)
            .service(api::ready)
            .service(metrics::metrics)
            .service(metrics::latency_status)
            .service(api::public_backends)
            .service(api::assets)
            .service(grid_api::grids)
            .service(grid_api::create_grid)
            .service(grid_api::grid_policy)
            .service(grid_api::grid_detail)
            .service(grid_api::grid_update_risk)
            .service(grid_api::grid_levels)
            .service(grid_api::grid_orders)
            .service(grid_api::grid_fills)
            .service(grid_api::grid_pnl)
            .service(grid_api::grid_transfers)
            .service(grid_api::grid_action)
            .service(grid_api::grid_funds)
            .service(private_assets::private_assets)
            .service(private_events::private_events)
            .service(private_stream::private_stream)
            .service(api::wallet_transfer)
            .service(api::wallet_transfers)
            .service(api::perp_positions)
            .service(api::perp_account)
            .service(api::place_conditional)
            .service(api::perp_conditionals)
            .service(api::perp_conditional)
            .service(api::cancel_perp_conditional)
            .service(api::book)
            .service(api::events)
            .service(api::place)
            .service(api::place_batch)
            .service(api::order_status)
            .service(api::freeze_preview)
            .service(api::cancel)
            .service(api::cancel_batch)
            .service(api::amend)
            .service(api::configure_symbol)
            .service(delivery_api::contracts)
            .service(delivery_api::mark)
            .service(delivery_api::positions)
            .service(delivery_api::account)
            .service(delivery_api::orders)
            .service(delivery_api::settlements)
            .service(exchange_api::place_order)
            .service(exchange_api::cancel_replace)
            .service(exchange_api::cancel_order)
            .service(exchange_api::query_order)
            .service(exchange_api::perp_place_order)
            .service(exchange_api::perp_cancel_order)
            .service(exchange_api::perp_query_order)
            .service(exchange_api::open_orders)
            .service(exchange_api::perp_open_orders)
            .service(exchange_api::cancel_open_orders)
            .service(exchange_api::perp_all_open_orders)
            .service(exchange_api::account)
            .service(exchange_api::exchange_info)
            .service(exchange_api::perp_exchange_info)
            .service(exchange_api::server_time)
            .service(exchange_api::spot_rate_limit_order)
            .service(exchange_api::perp_rate_limit_order)
            .service(exchange_api::spot_all_orders)
            .service(exchange_api::perp_all_orders)
            .service(exchange_api::spot_my_trades)
            .service(exchange_api::perp_user_trades)
            .service(exchange_api::perp_income)
            .service(exchange_api::perp_position_risk)
            .service(market_data_api::spot_depth)
            .service(market_data_api::spot_trades)
            .service(market_data_api::spot_historical_trades)
            .service(market_data_api::spot_agg_trades)
            .service(market_data_api::spot_klines)
            .service(market_data_api::spot_ticker_24hr)
            .service(market_data_api::spot_ticker_book)
            .service(market_data_api::perp_depth)
            .service(market_data_api::perp_trades)
            .service(market_data_api::perp_historical_trades)
            .service(market_data_api::perp_agg_trades)
            .service(market_data_api::perp_klines)
            .service(market_data_api::perp_ticker_24hr)
            .service(market_data_api::perp_ticker_book)
            .service(market_data_api::perp_premium_index)
            .service(market_data_api::perp_funding_rate)
            .service(market_data_api::perp_open_interest)
            .service(options_api::contract_handler)
            .service(options_api::contracts_handler)
            .service(options_api::chain_handler)
            .service(options_api::mark_handler)
            .service(options_api::orders_handler)
            .service(options_api::place_handler)
            .service(options_api::place_batch_handler)
            .service(options_api::order_handler)
            .service(options_api::cancel_handler)
            .service(options_api::cancel_batch_handler)
            .service(options_api::amend_handler)
            .service(options_api::state_handler)
            .service(options_api::overview_handler)
            .service(options_api::account_handler)
            .service(options_api::positions_handler)
            .service(options_api::margin_handler)
            .service(options_api::margin_quote_handler)
            .service(options_api::settlement_handler)
            .service(options_api::cancel_all_handler)
            .service(options_api::delete_orders_handler)
            .service(user_data::create_spot_stream_key)
            .service(user_data::keepalive_spot_stream_key)
            .service(user_data::delete_spot_stream_key)
            .service(user_data::create_perp_listen_key)
            .service(user_data::keepalive_perp_listen_key)
            .service(user_data::delete_perp_listen_key)
            .service(eapi::ping)
            .service(eapi::time)
            .service(eapi::exchange_info_handler)
            .service(eapi::depth_handler)
            .service(eapi::trades_handler)
            .service(eapi::historical_trades_handler)
            .service(eapi::klines_handler)
            .service(eapi::mark_handler)
            .service(eapi::ticker_handler)
            .service(eapi::index_handler)
            .service(eapi::open_interest)
            .service(eapi::exercise_history)
            .service(eapi::margin_account)
            .service(eapi::account_alias)
            .service(eapi::position_handler)
            .service(eapi::place_order)
            .service(eapi::cancel_order)
            .service(eapi::query_order)
            .service(eapi::open_orders)
            .service(eapi::history_orders)
            .service(eapi::user_trades)
            .service(eapi::batch_orders)
            .service(eapi::batch_cancel)
            .service(eapi::all_open_orders)
            .service(eapi::all_open_orders_by_underlying)
            .service(eapi::commission)
            .service(eapi::exercise_record)
            .service(eapi::bill_handler)
            .service(eapi::create_listen_key)
            .service(eapi::keepalive_listen_key)
            .service(eapi::close_listen_key)
            .service(private_stream::unified_private_stream)
            .service(private_stream::unified_stream_alias)
            .service(options_private::create_native_key)
            .service(options_private::keepalive_native_key)
            .service(options_private::delete_native_key)
    });
    let builder = if opt.workers > 0 {
        builder.workers(opt.workers)
    } else {
        builder
    };
    let drain_limiter = limiter_arc;
    let server = builder
        .backlog(opt.backlog.max(1_024))
        .disable_signals()
        .shutdown_timeout(shutdown_secs)
        .shutdown_signal(async move {
            matchengine_service::shutdown_signal().await;
            drain_health.begin_drain();
            let active = drain_limiter.stats().active;
            drain_limiter.drain();
            let _ = drain_user_data
                .desk_keys
                .close_all(1012, "server draining; reconnect");
            let _ = drain_private.close_all_for_drain();
            drain_health.record_drained_sockets(active);
            drain_private.shutdown();
            drain_keys.shutdown();
            // Keep the listener up briefly so the readiness flip and the
            // retryable `503 draining` envelope reach clients/proxies before
            // Actix stops accepting connections and drains in-flight work.
            if !drain_delay.is_zero() {
                tokio::time::sleep(drain_delay).await;
            }
        })
        .bind(&opt.addr)?;

    println!(
        "order system BFF: http://{} (all users; targets {}; legacy spot engine {})",
        opt.addr, target_summary, opt.engine
    );
    let _health_server = health_server;
    server.run().await?;
    phase_task.abort();
    if let Some(task) = reloader_task {
        task.abort();
    }
    Ok(())
}
