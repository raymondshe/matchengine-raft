//! Shared collateral-bridge worker/admin CLI helpers.
//!
//! Product binaries keep only their clap argument definitions; worker setup,
//! output formatting, admin reads and the shutdown loop are shared here.

use anyhow::Result;
use anyhow::bail;

use crate::bridge::BridgeProductClient;
use crate::bridge::BridgeWorker;
use crate::bridge::SpotBridgeClient;

/// Configuration for one bridge worker run or reconciliation.
#[derive(Clone, Debug)]
pub struct BridgeRunConfig {
    pub product_addr: String,
    pub spot_addr: String,
    pub escrow_user: u64,
    pub asset: u32,
    pub poll_ms: u64,
    pub limit: usize,
    pub reconcile_ms: u64,
    pub stuck_ms: u64,
}

/// Parses a numeric asset id or hashes the asset code with the product's
/// `asset_id` function.
pub fn parse_asset(value: &str, asset_id: fn(&str) -> u32) -> u32 {
    if !value.is_empty() && value.chars().all(|character| character.is_ascii_digit()) {
        value.parse().unwrap_or_else(|_| asset_id(value))
    } else {
        asset_id(value)
    }
}

/// Runs one bridge worker until SIGINT/SIGTERM, printing the same start/stop
/// lines as the standalone worker binaries.
pub async fn run_bridge<P, S>(config: &BridgeRunConfig) -> Result<()>
where
    P: BridgeProductClient,
    S: SpotBridgeClient<P::Amount>,
{
    let mut worker = BridgeWorker::<P, S>::connect(
        &config.product_addr,
        &config.spot_addr,
        config.escrow_user,
        config.asset,
    )
    .await?
    .with_poll(std::time::Duration::from_millis(config.poll_ms))
    .with_limit(config.limit)
    .with_reconcile_interval(std::time::Duration::from_millis(config.reconcile_ms))
    .with_stuck_after(std::time::Duration::from_millis(config.stuck_ms));
    println!(
        "{} bridge: {}={} spot={} escrow_user={} asset={}",
        P::PRODUCT,
        P::PRODUCT,
        config.product_addr,
        config.spot_addr,
        config.escrow_user,
        config.asset
    );
    worker
        .run_until(matchengine_service::shutdown_signal())
        .await;
    let stats = worker.stats();
    println!(
        "{} bridge stopped: steps={} completed={} failed={} failures={} reconciliations={} stuck={}",
        P::PRODUCT,
        stats.steps,
        stats.completed,
        stats.failed,
        stats.failures,
        stats.reconciliations,
        stats.stuck
    );
    Ok(())
}

/// Runs one reconciliation and prints the report line.
pub async fn reconcile_bridge<P, S>(config: &BridgeRunConfig) -> Result<()>
where
    P: BridgeProductClient,
    S: SpotBridgeClient<P::Amount>,
{
    let mut worker = BridgeWorker::<P, S>::connect(
        &config.product_addr,
        &config.spot_addr,
        config.escrow_user,
        config.asset,
    )
    .await?
    .with_limit(config.limit)
    .with_stuck_after(std::time::Duration::from_millis(config.stuck_ms));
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
    Ok(())
}

/// Creates one durable bridge transfer and prints the created record line.
pub async fn begin_bridge<P: BridgeProductClient>(
    product_addr: &str,
    asset: u32,
    transfer_id: u128,
    user: u64,
    amount: P::Amount,
    deposit: bool,
) -> Result<()> {
    let client = P::connect_product(product_addr).await?;
    let outcome = client
        .begin_bridge_transfer(
            transfer_id,
            user,
            asset,
            amount,
            deposit,
            matchengine_service::now_ms(),
        )
        .await?;
    if let Some(code) = outcome.rejected_code {
        bail!("{code}");
    }
    println!(
        "{} transfer {} for user {} asset {} amount {} created at seq {}",
        if deposit { "deposit" } else { "withdraw" },
        transfer_id,
        user,
        asset,
        amount,
        outcome.seq
    );
    Ok(())
}

/// Prints one transfer as pretty JSON.
pub async fn status_bridge<P: BridgeProductClient>(
    product_addr: &str,
    transfer_id: u128,
) -> Result<()> {
    let client = P::connect_product(product_addr).await?;
    let transfer = client.bridge_transfer(transfer_id).await?;
    println!("{}", serde_json::to_string_pretty(&transfer)?);
    Ok(())
}

/// Prints one transfer list page as pretty JSON.
pub async fn list_bridge<P: BridgeProductClient>(
    product_addr: &str,
    state: &str,
    limit: usize,
) -> Result<()> {
    let client = P::connect_product(product_addr).await?;
    let transfers = client.bridge_transfers(state, limit).await?;
    println!("{}", serde_json::to_string_pretty(&transfers)?);
    Ok(())
}
