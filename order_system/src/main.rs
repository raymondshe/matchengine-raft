mod api;
mod engine_grpc;
mod exchange_api;
mod freeze;
mod ledger_flow;
mod perp_flow;
mod state;

#[cfg(test)]
mod ledger_order_entry_test;
#[cfg(test)]
mod perp_order_entry_test;

use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use actix_web::App;
use actix_web::HttpServer;
use actix_web::middleware::Logger;
use actix_web::web;
use clap::Parser;

use crate::freeze::Product;
use crate::state::DEFAULT_ORDER_WAIT_MS;
use crate::state::OrderEntryMode;
use crate::state::TargetSpec;
use crate::state::TargetsFile;

/// Standalone demo order desk for a running matchengine-raft node.
#[derive(Parser, Debug)]
#[command(about = "Demo order desk WebUI for a running matchengine-raft node")]
struct Opt {
    /// Address for the demo WebUI and its BFF API.
    #[arg(long, default_value = "127.0.0.1:24300")]
    addr: String,

    /// Actix worker threads. 0 keeps the actix default (host CPU count); on a
    /// CPU-limited pod pin this to the limit to avoid oversubscription.
    #[arg(long, env = "ORDER_SYSTEM_WORKERS", default_value_t = 0)]
    workers: usize,

    /// JSON file with one target per engine/symbol. When omitted, the legacy
    /// --engine/--perp-engine flags build `spot` and `perpetual` targets.
    #[arg(long, env = "ORDER_TARGETS")]
    targets: Option<PathBuf>,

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
    let targets = if let Some(path) = &opt.targets {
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
            engine_members: Vec::new(),
            ledger_addr: opt.ledger_addr.clone(),
            ledger_target: opt.ledger_target,
            order_entry: None,
            perp_ledger_addr: None,
            perp_instrument: None,
            perp_target: None,
            perp_mark_addr: None,
        }];
        if let Some(engine) = opt.perp_engine.clone() {
            targets.push(TargetSpec {
                id: "perpetual".to_string(),
                label: "Perpetual".to_string(),
                engine,
                engine_id: opt.perp_engine_id,
                product: Product::Perpetual,
                engine_members: Vec::new(),
                ledger_addr: None,
                ledger_target: None,
                order_entry: None,
                perp_ledger_addr: opt.perp_ledger_addr.clone(),
                perp_instrument: Some(opt.perp_instrument),
                perp_target: opt.perp_target.or(opt.ledger_target),
                perp_mark_addr: opt.perp_mark_addr.clone(),
            });
        }
        targets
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
    }
    let app = state::DemoApp::new_with_config(
        targets,
        order_entry,
        Duration::from_millis(opt.order_wait_ms),
    );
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
    let app = web::Data::new(app);

    let builder = HttpServer::new(move || {
        App::new()
            .wrap(Logger::default())
            .app_data(app.clone())
            .app_data(web::JsonConfig::default().limit(1024 * 1024))
            .service(api::redirect)
            .service(api::redirect_demo)
            .service(api::index)
            .service(api::js)
            .service(api::css)
            .service(api::health)
            .service(api::ready)
            .service(api::backends)
            .service(api::state)
            .service(api::assets)
            .service(api::wallet_transfer)
            .service(api::wallet_transfers)
            .service(api::perp_positions)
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
            .service(exchange_api::place_order)
            .service(exchange_api::cancel_order)
            .service(exchange_api::query_order)
            .service(exchange_api::open_orders)
            .service(exchange_api::account)
            .service(exchange_api::exchange_info)
            .service(exchange_api::server_time)
    });
    let builder = if opt.workers > 0 {
        builder.workers(opt.workers)
    } else {
        builder
    };
    let server = builder.bind(&opt.addr)?;

    println!(
        "demo order desk: http://{}/demo/ (all users; targets {}; legacy spot engine {})",
        opt.addr, target_summary, opt.engine
    );
    server.run().await?;
    Ok(())
}
