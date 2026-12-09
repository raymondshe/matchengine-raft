//! Collateral-bridge worker and admin CLI.
//!
//! The worker moves USDT between the spot ledger's options-escrow account and the
//! option ledger's user collateral account. `deposit`/`withdraw` create the
//! durable transfer record; `run` processes pending records; `reconcile`
//! compares the spot escrow with option user liabilities.

use std::time::Duration;

use anyhow::Context;
use anyhow::Result;
use clap::Parser;
use clap::Subcommand;
use matchengine_options_ledger::bridge::BridgeWorker;
use matchengine_options_ledger::bridge::now_ms;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::types::BridgeDirection;
use matchengine_options_ledger::types::asset_id;
use matchengine_raft::order_book::Fixed;

#[derive(Parser, Debug)]
#[command(about = "Spot <-> option collateral bridge worker")]
struct Opt {
    /// Option ledger API address (`host:port` or an `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7200", global = true)]
    options_addr: String,
    /// Spot ledger API address (`host:port` or an `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7000", global = true)]
    spot_addr: String,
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
    let asset = parse_asset(&opt.asset);
    match &opt.command {
        Command::Run => {
            let mut worker =
                BridgeWorker::connect(&opt.options_addr, &opt.spot_addr, opt.escrow_user, asset)
                    .await?
                    .with_poll(Duration::from_millis(opt.poll_ms))
                    .with_limit(opt.limit)
                    .with_reconcile_interval(Duration::from_millis(opt.reconcile_ms))
                    .with_stuck_after(Duration::from_millis(opt.stuck_ms));
            println!(
                "option bridge: option={} spot={} escrow_user={} asset={}",
                opt.options_addr, opt.spot_addr, opt.escrow_user, asset
            );
            worker
                .run_until(async {
                    matchengine_options_ledger::shutdown_signal().await;
                })
                .await;
            let stats = worker.stats();
            println!(
                "option bridge stopped: steps={} completed={} failed={} failures={} reconciliations={} stuck={}",
                stats.steps,
                stats.completed,
                stats.failed,
                stats.failures,
                stats.reconciliations,
                stats.stuck
            );
        }
        Command::Deposit {
            transfer_id,
            user,
            amount,
        } => {
            begin(
                &opt,
                asset,
                *transfer_id,
                *user,
                amount,
                BridgeDirection::Deposit,
            )
            .await?;
        }
        Command::Withdraw {
            transfer_id,
            user,
            amount,
        } => {
            begin(
                &opt,
                asset,
                *transfer_id,
                *user,
                amount,
                BridgeDirection::Withdraw,
            )
            .await?;
        }
        Command::Status { transfer_id } => {
            let client = option(&opt)?;
            let transfer = client.bridge_transfer(*transfer_id).await?;
            println!("{}", serde_json::to_string_pretty(&transfer)?);
        }
        Command::List { state, limit } => {
            let client = option(&opt)?;
            let transfers = client.bridge_transfers(state, *limit).await?;
            println!("{}", serde_json::to_string_pretty(&transfers)?);
        }
        Command::Reconcile => {
            let mut worker =
                BridgeWorker::connect(&opt.options_addr, &opt.spot_addr, opt.escrow_user, asset)
                    .await?
                    .with_limit(opt.limit)
                    .with_stuck_after(Duration::from_millis(opt.stuck_ms));
            let reconcile = worker.reconcile().await?;
            println!(
                "reconcile: spot_escrow={} liability={} backed={} pending={} failed={} stuck={}",
                reconcile.spot_escrow,
                reconcile.liability,
                reconcile.backed,
                reconcile.pending,
                reconcile.failed,
                reconcile.stuck
            );
        }
    }
    Ok(())
}

fn parse_asset(value: &str) -> u32 {
    if !value.is_empty() && value.chars().all(|character| character.is_ascii_digit()) {
        value.parse().unwrap_or_else(|_| asset_id(value))
    } else {
        asset_id(value)
    }
}

fn option(opt: &Opt) -> Result<OptionLedgerClient> {
    OptionLedgerClient::connect_lazy_uri(&opt.options_addr)
        .with_context(|| format!("connect option ledger {}", opt.options_addr))
}

async fn begin(
    opt: &Opt,
    asset: u32,
    transfer_id: u128,
    user: u64,
    amount: &str,
    direction: BridgeDirection,
) -> Result<()> {
    let amount: Fixed = amount
        .parse()
        .with_context(|| format!("parse amount {amount:?}"))?;
    let client = option(opt)?;
    let response = client
        .begin_bridge_transfer(transfer_id, user, asset, amount, direction, now_ms())
        .await?;
    if let matchengine_options_ledger::types::OptionOutcome::Rejected { code } = response.outcome {
        anyhow::bail!("{}", code.as_str());
    }
    println!(
        "{} transfer {} for user {} asset {} amount {} created at seq {}",
        direction.as_str(),
        transfer_id,
        user,
        asset,
        amount,
        response.seq
    );
    Ok(())
}
