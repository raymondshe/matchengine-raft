//! Collateral-bridge worker and admin CLI.
//!
//! The worker moves USDT between the spot ledger's options-escrow account and the
//! option ledger's user collateral account. `deposit`/`withdraw` create the
//! durable transfer record; `run` processes pending records; `reconcile`
//! compares the spot escrow with option user liabilities.

use anyhow::Context;
use anyhow::Result;
use clap::Parser;
use clap::Subcommand;
use matchengine_ledger::bridge::RoutedLedgerClient;
use matchengine_ledger_kit::bridge_cli;
use matchengine_ledger_kit::bridge_cli::BridgeRunConfig;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::types::asset_id;
use matchengine_raft::order_book::Fixed;

#[derive(Parser, Debug)]
#[command(about = "Spot <-> option collateral bridge worker")]
struct Opt {
    /// Option ledger API address (`host:port` or an `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7200", global = true)]
    options_addr: String,
    /// Spot ledger API address (`host:port` or an `http://` URI). Used when
    /// `--spot-route` is omitted.
    #[arg(long, default_value = "127.0.0.1:7000", global = true)]
    spot_addr: String,
    /// Repeatable routed spot shard mapping `from:to=addr` (half-open user
    /// range; omit `to` or use `max` for unbounded). When present, replaces
    /// `--spot-addr` for user and escrow routing.
    #[arg(long = "spot-route", global = true)]
    spot_routes: Vec<String>,
    /// Reserved spot user id that holds the option escrow balance.
    #[arg(long, default_value_t = u64::MAX, global = true)]
    escrow_user: u64,
    /// Collateral asset code (USDT) or numeric asset id.
    #[arg(long, default_value = "USDT", global = true)]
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
    /// Create a spot -> option deposit transfer.
    Deposit {
        #[arg(long)]
        transfer_id: u128,
        #[arg(long)]
        user: u64,
        #[arg(long)]
        amount: String,
    },
    /// Create a option -> spot withdrawal transfer.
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
        product_addr: opt.options_addr.clone(),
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
            bridge_cli::run_bridge::<OptionLedgerClient, RoutedLedgerClient>(&config).await?;
        }
        Command::Reconcile => {
            bridge_cli::reconcile_bridge::<OptionLedgerClient, RoutedLedgerClient>(&config).await?;
        }
        Command::Deposit {
            transfer_id,
            user,
            amount,
        } => {
            let amount: Fixed = amount
                .parse()
                .with_context(|| format!("parse amount {amount:?}"))?;
            bridge_cli::begin_bridge::<OptionLedgerClient>(
                &opt.options_addr,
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
            bridge_cli::begin_bridge::<OptionLedgerClient>(
                &opt.options_addr,
                asset,
                *transfer_id,
                *user,
                amount,
                false,
            )
            .await?;
        }
        Command::Status { transfer_id } => {
            bridge_cli::status_bridge::<OptionLedgerClient>(&opt.options_addr, *transfer_id)
                .await?;
        }
        Command::List { state, limit } => {
            bridge_cli::list_bridge::<OptionLedgerClient>(&opt.options_addr, state, *limit).await?;
        }
    }
    Ok(())
}
