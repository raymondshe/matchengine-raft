//! Collateral-bridge worker and admin CLI.
//!
//! The worker moves the base collateral coin between the spot ledger's
//! delivery-escrow account and the delivery ledger's user collateral account.
//! `deposit`/`withdraw` create the durable transfer record; `run` processes
//! pending records; `reconcile` compares the spot escrow with delivery user
//! liabilities.

use anyhow::Context;
use anyhow::Result;
use clap::Parser;
use clap::Subcommand;
use matchengine_delivery_ledger::client::DeliveryLedgerClient;
use matchengine_delivery_ledger::types::asset_id;
use matchengine_ledger::bridge::RoutedLedgerClient;
use matchengine_ledger_kit::bridge_cli;
use matchengine_ledger_kit::bridge_cli::BridgeRunConfig;
use matchengine_raft::order_book::Fixed;

#[derive(Parser, Debug)]
#[command(about = "Spot <-> delivery collateral bridge worker")]
struct Opt {
    /// Delivery ledger API address (`host:port` or an `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7200", global = true)]
    delivery_addr: String,
    /// Spot ledger API address (`host:port` or an `http://` URI). Used when
    /// `--spot-route` is omitted.
    #[arg(long, default_value = "127.0.0.1:7000", global = true)]
    spot_addr: String,
    /// Repeatable routed spot shard mapping `from:to=addr` (half-open user
    /// range; omit `to` or use `max` for unbounded). When present, replaces
    /// `--spot-addr` for user and escrow routing.
    #[arg(long = "spot-route", global = true)]
    spot_routes: Vec<String>,
    /// Reserved spot user id that holds the delivery escrow balance.
    #[arg(long, default_value_t = u64::MAX, global = true)]
    escrow_user: u64,
    /// Collateral asset code (the contract base coin, e.g. BTC) or numeric id.
    #[arg(long, default_value = "BTC", global = true)]
    asset: String,
    /// Worker poll interval.
    #[arg(long, default_value_t = 250, global = true)]
    poll_ms: u64,
    /// Maximum pending transfers processed per tick.
    #[arg(long, default_value_t = 64, global = true)]
    limit: usize,
    /// Reconciliation interval.
    #[arg(long, default_value_t = 10_000, global = true)]
    reconcile_ms: u64,
    /// A non-terminal transfer older than this is reported as stuck.
    #[arg(long, default_value_t = 60_000, global = true)]
    stuck_ms: u64,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Process pending transfers until Ctrl-C.
    Run,
    /// Create a spot -> delivery deposit transfer.
    Deposit {
        #[arg(long)]
        transfer_id: u128,
        #[arg(long)]
        user: u64,
        #[arg(long)]
        amount: String,
    },
    /// Create a delivery -> spot withdrawal transfer.
    Withdraw {
        #[arg(long)]
        transfer_id: u128,
        #[arg(long)]
        user: u64,
        #[arg(long)]
        amount: String,
    },
    /// Print one transfer.
    Status {
        #[arg(long)]
        transfer_id: u128,
    },
    /// List transfers by state (`pending`, `all`, `complete`, `failed`).
    List {
        #[arg(long, default_value = "pending")]
        state: String,
        #[arg(long, default_value_t = 64)]
        limit: usize,
    },
    /// Run one reconciliation and print the result.
    Reconcile,
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    let opt = Opt::parse();
    let asset = bridge_cli::parse_asset(&opt.asset, asset_id);
    let spot_addr = if opt.spot_routes.is_empty() {
        opt.spot_addr.clone()
    } else {
        opt.spot_routes.join(";")
    };
    let config = BridgeRunConfig {
        product_addr: opt.delivery_addr.clone(),
        spot_addr,
        escrow_user: opt.escrow_user,
        asset,
        poll_ms: opt.poll_ms,
        limit: opt.limit,
        reconcile_ms: opt.reconcile_ms,
        stuck_ms: opt.stuck_ms,
    };
    match &opt.command {
        Command::Run => {
            bridge_cli::run_bridge::<DeliveryLedgerClient, RoutedLedgerClient>(&config).await?;
        }
        Command::Reconcile => {
            bridge_cli::reconcile_bridge::<DeliveryLedgerClient, RoutedLedgerClient>(&config)
                .await?;
        }
        Command::Deposit {
            transfer_id,
            user,
            amount,
        } => {
            let amount: Fixed = amount
                .parse()
                .with_context(|| format!("parse amount {amount:?}"))?;
            bridge_cli::begin_bridge::<DeliveryLedgerClient>(
                &opt.delivery_addr,
                asset,
                *transfer_id,
                *user,
                amount,
                true,
            )
            .await?;
        }
        Command::Withdraw {
            transfer_id,
            user,
            amount,
        } => {
            let amount: Fixed = amount
                .parse()
                .with_context(|| format!("parse amount {amount:?}"))?;
            bridge_cli::begin_bridge::<DeliveryLedgerClient>(
                &opt.delivery_addr,
                asset,
                *transfer_id,
                *user,
                amount,
                false,
            )
            .await?;
        }
        Command::Status { transfer_id } => {
            bridge_cli::status_bridge::<DeliveryLedgerClient>(&opt.delivery_addr, *transfer_id)
                .await?;
        }
        Command::List { state, limit } => {
            bridge_cli::list_bridge::<DeliveryLedgerClient>(&opt.delivery_addr, state, *limit)
                .await?;
        }
    }
    Ok(())
}
