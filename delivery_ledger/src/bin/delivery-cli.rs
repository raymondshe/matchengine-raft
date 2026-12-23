//! Small delivery-ledger admin/read CLI for the V1 demo.
//!
//! `configure-contract` is idempotent enough for a demo bootstrap: if the
//! contract already exists it prints it and does not fail. Account/position
//! reads are JSON.

use anyhow::Context;
use anyhow::Result;
use clap::Parser;
use clap::Subcommand;
use matchengine_delivery_ledger::client::DeliveryLedgerClient;
use matchengine_delivery_ledger::types::ContractSpec;
use matchengine_delivery_ledger::types::DeliveryCommand;
use matchengine_delivery_ledger::types::DeliveryContractStatus;
use matchengine_delivery_ledger::types::DeliveryMarginTier;
use matchengine_delivery_ledger::types::asset_id;
use matchengine_raft::order_book::Fixed;

#[derive(Parser, Debug)]
#[command(about = "Delivery-ledger contract/account/position admin CLI")]
struct Opt {
    /// Delivery ledger API address (`host:port` or an `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7200", global = true)]
    delivery_addr: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
#[allow(clippy::large_enum_variant)]
enum Command {
    /// Configure one linear contract if it does not exist yet.
    ConfigureContract {
        #[arg(long, default_value_t = 1)]
        contract: u32,
        #[arg(long, default_value_t = 1)]
        target: u64,
        #[arg(long, default_value_t = 1)]
        symbol_id: u32,
        /// Base asset code (for example BTC).
        #[arg(long)]
        base: String,
        /// Quote/settlement asset code (for example USDT).
        #[arg(long)]
        quote: String,
        #[arg(long, default_value = "100")]
        multiplier: String,
        #[arg(long, default_value = "0.1")]
        price_tick: String,
        #[arg(long, default_value = "1")]
        qty_step: String,
        #[arg(long, default_value = "1")]
        min_order: String,
        #[arg(long, default_value_t = 20)]
        max_leverage: u32,
        #[arg(long, default_value = "0.0002")]
        maker_fee: String,
        #[arg(long, default_value = "0.0005")]
        taker_fee: String,
        #[arg(long)]
        settlement_fee: Option<String>,
        #[arg(long, default_value = "0.01")]
        liquidation_fee: String,
        #[arg(long, default_value = "1000000")]
        max_position: String,
        #[arg(long, default_value = "1000000")]
        max_order: String,
        #[arg(long, default_value = "0.005")]
        maintenance_margin: String,
        #[arg(long, default_value = "0")]
        maintenance_amount: String,
        #[arg(long, default_value_t = 500)]
        price_band_bps: u32,
        #[arg(long, default_value_t = 1)]
        insurance_pool: u32,
        #[arg(long, default_value_t = 4_102_444_800_000)]
        expiry_ts: u64,
        #[arg(long, default_value_t = 0)]
        last_trade_ts: u64,
        #[arg(long, default_value_t = 0)]
        settlement_ts: u64,
        #[arg(long, default_value = "trading")]
        status: String,
    },
    /// Submit the atomic administrative close (expire working orders,
    /// settle open positions at the price or fresh mark, release holds and
    /// delist).
    AdminCloseContract {
        #[arg(long, default_value_t = 1)]
        contract: u32,
        #[arg(long)]
        price: Option<String>,
        #[arg(long, default_value = "delivery-cli admin close")]
        reason: String,
    },
    /// Update mutable display metadata (`contractType`/`displayAlias`) on an
    /// existing contract without restarting the ledger.
    UpdateContractSpec {
        #[arg(long, default_value_t = 1)]
        contract: u32,
        /// `currentQuarter` or `nextQuarter`.
        #[arg(long)]
        contract_type: String,
        #[arg(long)]
        display_alias: String,
    },
    /// Print one contract as JSON.
    Contract {
        #[arg(long, default_value_t = 1)]
        contract: u32,
    },
    /// Print one account as JSON.
    Account {
        #[arg(long)]
        user: u64,
        /// Asset code (for example USDT) or a numeric asset id.
        #[arg(long)]
        asset: String,
    },
    /// Print one user's positions as JSON.
    Positions {
        #[arg(long)]
        user: u64,
    },
    /// Set one contract's lifecycle status (listed|trading|close_only|expiry_halt|settling|settled|delisted).
    ContractStatus {
        #[arg(long, default_value_t = 1)]
        contract: u32,
        #[arg(long)]
        status: String,
    },
    /// Print one contract's immutable settlement record as JSON.
    Settlement {
        #[arg(long, default_value_t = 1)]
        contract: u32,
    },
    /// Print one contract's user settlement records as JSON.
    SettlementRecords {
        #[arg(long, default_value_t = 1)]
        contract: u32,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// Record the settlement price and page one settlement batch (admin/demo).
    SettleBatch {
        #[arg(long, default_value_t = 1)]
        contract: u32,
        #[arg(long, default_value_t = 1)]
        epoch: u64,
        #[arg(long)]
        price: String,
        #[arg(long)]
        settlement_ts: u64,
        #[arg(long)]
        window_start_ms: u64,
        #[arg(long)]
        window_end_ms: u64,
        #[arg(long)]
        sample_count: u32,
        #[arg(long, default_value = "delivery-cli")]
        evidence: String,
        #[arg(long, default_value_t = 100)]
        max_positions: u32,
    },
    /// Print crossed liquidation candidates at one mark as JSON.
    Liquidations {
        #[arg(long, default_value_t = 1)]
        contract: u32,
        #[arg(long)]
        mark: String,
        #[arg(long, default_value_t = 100)]
        limit: usize,
    },
    /// Submit one mark-price liquidation decision (admin/demo).
    Liquidate {
        #[arg(long)]
        decision_id: u128,
        #[arg(long)]
        user: u64,
        #[arg(long, default_value_t = 1)]
        contract: u32,
        #[arg(long)]
        position_seq: u64,
        #[arg(long)]
        volume: String,
        #[arg(long)]
        mark_epoch: u64,
        #[arg(long)]
        mark: String,
        /// Pair the liquidation with engine-order ADL and an insurance-vault
        /// backstop at the bankruptcy price.
        #[arg(long, action = clap::ArgAction::SetTrue)]
        auction: bool,
    },
    /// Print non-terminal ADL/backstop auction orders for one contract.
    RiskOrders {
        #[arg(long, default_value_t = 1)]
        contract: u32,
        #[arg(long, default_value_t = 256)]
        limit: usize,
    },
    /// Print the backstop-vault account and positions.
    Backstop {
        #[arg(long)]
        asset: String,
    },
    /// Print one grouped insurance pool as JSON.
    Insurance {
        #[arg(long, default_value_t = 1)]
        pool: u32,
    },
    /// Fund a grouped insurance pool from the external boundary (admin/demo).
    FundInsurance {
        #[arg(long)]
        transfer_id: u128,
        #[arg(long, default_value_t = 1)]
        pool: u32,
        #[arg(long)]
        asset: String,
        #[arg(long)]
        amount: String,
    },
    /// Resolve one engine sequence to its delivery order as JSON.
    OrderBySequence {
        #[arg(long, default_value_t = 1)]
        target: u64,
        #[arg(long)]
        sequence: u64,
    },
    /// Print one delivery order by ledger order id as JSON.
    Order {
        #[arg(long)]
        order_id: u128,
    },
    /// Cancel one order; already-terminal orders are an idempotent no-op.
    Cancel {
        #[arg(long)]
        order_id: u128,
    },
    /// Print one target's close-only gate as JSON.
    TargetStatus {
        #[arg(long, default_value_t = 1)]
        target: u64,
    },
    /// Clear a target's close-only gate (operator recovery).
    OpenTarget {
        #[arg(long, default_value_t = 1)]
        target: u64,
        #[arg(long, default_value = "operator reopen")]
        reason: String,
    },
    /// Add one Raft learner (follower) to the cluster.
    AddLearner {
        #[arg(long)]
        id: u64,
        #[arg(long)]
        addr: String,
        #[arg(long, default_value_t = true)]
        blocking: bool,
    },
    /// Replace the voter set; learners must already be registered.
    ChangeMembership {
        #[arg(long = "voter", num_args = 1..)]
        voters: Vec<u64>,
        #[arg(long, default_value_t = false)]
        retain: bool,
    },
    /// Transfer leadership to one voter.
    TransferLeader {
        #[arg(long)]
        id: u64,
    },
    /// Print local cluster membership as JSON.
    Cluster,
    /// Print the canonical state hash and durable counts as JSON.
    StateDigest,
    /// Print ledger stats as JSON.
    Stats,
    /// Print the pending outbox page as JSON.
    PendingOutbox {
        #[arg(long, default_value_t = 64)]
        limit: usize,
    },
    /// Print the deterministic asset id for a code.
    AssetId { code: String },
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> Result<()> {
    let opt = Opt::parse();
    let client = DeliveryLedgerClient::connect_lazy_uri(&opt.delivery_addr)
        .with_context(|| format!("connect delivery ledger {}", opt.delivery_addr))?;
    match opt.command {
        Command::ConfigureContract {
            contract,
            target,
            symbol_id,
            base,
            quote,
            multiplier,
            price_tick,
            qty_step,
            min_order,
            max_leverage,
            maker_fee,
            taker_fee,
            settlement_fee,
            liquidation_fee,
            max_position,
            max_order,
            maintenance_margin,
            maintenance_amount,
            price_band_bps,
            insurance_pool,
            expiry_ts,
            last_trade_ts,
            settlement_ts,
            status,
        } => {
            if let Some(existing) = client.contract(contract).await? {
                println!("{}", serde_json::to_string_pretty(&existing)?);
                return Ok(());
            }
            let taker_fee = parse_fixed(&taker_fee)?;
            let status = parse_status(&status)?;
            let spec = ContractSpec {
                contract_id: contract,
                target,
                symbol_id,
                base_asset: asset_id(&base),
                quote_asset: asset_id(&quote),
                contract_multiplier: parse_fixed(&multiplier)?,
                price_tick: parse_fixed(&price_tick)?,
                qty_step: parse_fixed(&qty_step)?,
                min_order: parse_fixed(&min_order)?,
                max_position: parse_fixed(&max_position)?,
                max_order: parse_fixed(&max_order)?,
                max_leverage,
                margin_tiers: vec![DeliveryMarginTier {
                    max_notional_base: Fixed::from_units(1_000_000_000),
                    max_leverage,
                    maintenance_margin_rate: parse_fixed(&maintenance_margin)?,
                    maintenance_amount_base: parse_fixed(&maintenance_amount)?,
                }],
                liquidation_fee_rate: parse_fixed(&liquidation_fee)?,
                maker_fee_rate: parse_fixed(&maker_fee)?,
                taker_fee_rate: taker_fee,
                settlement_fee_rate: match settlement_fee {
                    Some(value) => parse_fixed(&value)?,
                    None => taker_fee,
                },
                price_band_bps,
                insurance_pool,
                max_mark_age_ms: 5_000,
                max_mark_deviation_bps: 500,
                expiry_ts,
                last_trade_ts: if last_trade_ts == 0 {
                    expiry_ts
                } else {
                    last_trade_ts
                },
                settlement_ts: if settlement_ts == 0 {
                    expiry_ts.saturating_add(5_000)
                } else {
                    settlement_ts
                },
                cutoff_before_expiry_ms: 600_000,
                settlement_window_ms: 1_800_000,
                min_settlement_samples: 1_800,
                settlement_sources: Vec::new(),
                delist_after_ms: 0,
                status,
                contract_type:
                    matchengine_delivery_ledger::types::DeliveryContractType::CurrentQuarter,
                display_alias: format!("{base}{quote}_QUARTER"),
            };
            let response = client
                .submit(&DeliveryCommand::ConfigureContract { spec })
                .await?;
            if !response.is_ok() {
                anyhow::bail!("configure contract rejected: {:?}", response.outcome);
            }
            println!(
                "configured contract={contract} target={target} symbol={symbol_id} base={base} quote={quote} status={}",
                status.as_str()
            );
        }
        Command::Contract { contract } => {
            let contract = client.contract(contract).await?;
            println!("{}", serde_json::to_string_pretty(&contract)?);
        }
        Command::AdminCloseContract {
            contract,
            price,
            reason,
        } => {
            let price = match price {
                Some(value) => parse_fixed(&value)?,
                None => Fixed::ZERO,
            };
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |duration| duration.as_millis() as u64);
            let response = client
                .admin_close_contract(contract, price, now, &reason)
                .await?;
            println!("{}", serde_json::to_string_pretty(&response.outcome)?);
        }
        Command::UpdateContractSpec {
            contract,
            contract_type,
            display_alias,
        } => {
            let contract_type = match contract_type.trim().to_ascii_lowercase().as_str() {
                "currentquarter" | "current_quarter" | "current-quarter" => {
                    matchengine_delivery_ledger::types::DeliveryContractType::CurrentQuarter
                }
                "nextquarter" | "next_quarter" | "next-quarter" => {
                    matchengine_delivery_ledger::types::DeliveryContractType::NextQuarter
                }
                other => anyhow::bail!(
                    "invalid --contract-type {other:?}; expected currentQuarter or nextQuarter"
                ),
            };
            let response = client
                .update_contract_spec(contract, contract_type, &display_alias)
                .await?;
            println!("{}", serde_json::to_string_pretty(&response.outcome)?);
        }
        Command::Account { user, asset } => {
            let asset = parse_asset(&asset);
            let account = client.account(user, asset).await?;
            println!("{}", serde_json::to_string_pretty(&account)?);
        }
        Command::Positions { user } => {
            let positions = client.positions(user).await?;
            println!("{}", serde_json::to_string_pretty(&positions)?);
        }
        Command::ContractStatus { contract, status } => {
            let response = client
                .set_contract_status(contract, parse_status(&status)?)
                .await?;
            println!("{}", serde_json::to_string_pretty(&response.outcome)?);
        }
        Command::Settlement { contract } => {
            let settlement = client.settlement(contract).await?;
            println!("{}", serde_json::to_string_pretty(&settlement)?);
        }
        Command::SettlementRecords { contract, limit } => {
            let records = client.settlement_records(contract, limit).await?;
            println!("{}", serde_json::to_string_pretty(&records)?);
        }
        Command::SettleBatch {
            contract,
            epoch,
            price,
            settlement_ts,
            window_start_ms,
            window_end_ms,
            sample_count,
            evidence,
            max_positions,
        } => {
            let response = client
                .settle_delivery_batch(
                    contract,
                    epoch,
                    parse_fixed(&price)?,
                    settlement_ts,
                    window_start_ms,
                    window_end_ms,
                    sample_count,
                    evidence,
                    max_positions,
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&response.outcome)?);
        }
        Command::Liquidations {
            contract,
            mark,
            limit,
        } => {
            let risk = client
                .liquidations(contract, parse_fixed(&mark)?, limit)
                .await?;
            println!("{}", serde_json::to_string_pretty(&risk)?);
        }
        Command::Liquidate {
            decision_id,
            user,
            contract,
            position_seq,
            volume,
            mark_epoch,
            mark,
            auction,
        } => {
            let response = if auction {
                client
                    .start_liquidation_auction(
                        decision_id,
                        user,
                        contract,
                        position_seq,
                        parse_fixed(&volume)?,
                        mark_epoch,
                        parse_fixed(&mark)?,
                        "delivery-cli",
                        "admin",
                    )
                    .await?
            } else {
                client
                    .start_liquidation(
                        decision_id,
                        user,
                        contract,
                        position_seq,
                        parse_fixed(&volume)?,
                        mark_epoch,
                        parse_fixed(&mark)?,
                        "delivery-cli",
                        "admin",
                    )
                    .await?
            };
            println!("{}", serde_json::to_string_pretty(&response.outcome)?);
        }
        Command::RiskOrders { contract, limit } => {
            let orders = client.risk_orders(contract, limit).await?;
            println!("{}", serde_json::to_string_pretty(&orders)?);
        }
        Command::Backstop { asset } => {
            let view = client.backstop(parse_asset(&asset)).await?;
            println!("{}", serde_json::to_string_pretty(&view)?);
        }
        Command::Insurance { pool } => {
            let insurance = client.insurance(pool).await?;
            println!("{}", serde_json::to_string_pretty(&insurance)?);
        }
        Command::FundInsurance {
            transfer_id,
            pool,
            asset,
            amount,
        } => {
            let response = client
                .fund_insurance(
                    transfer_id,
                    pool,
                    parse_asset(&asset),
                    parse_fixed(&amount)?,
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&response.outcome)?);
        }
        Command::OrderBySequence { target, sequence } => {
            let order = client.order_by_sequence(target, sequence).await?;
            println!("{}", serde_json::to_string_pretty(&order)?);
        }
        Command::Order { order_id } => {
            let order = client.order(order_id).await?;
            println!("{}", serde_json::to_string_pretty(&order)?);
        }
        Command::Cancel { order_id } => {
            let response = client.cancel_intent(order_id).await?;
            println!("{}", serde_json::to_string_pretty(&response)?);
        }
        Command::TargetStatus { target } => {
            let status = client.target_status(target).await?;
            println!("{}", serde_json::to_string_pretty(&status)?);
        }
        Command::OpenTarget { target, reason } => {
            let response = client.set_target_status(target, false, &reason).await?;
            println!("{}", serde_json::to_string_pretty(&response.outcome)?);
        }
        Command::AddLearner { id, addr, blocking } => {
            client.add_learner(id, &addr, blocking).await?;
            println!("learner {id} added");
        }
        Command::ChangeMembership { voters, retain } => {
            client.change_membership(&voters, retain).await?;
            println!("voters {voters:?} applied");
        }
        Command::TransferLeader { id } => {
            client.transfer_leader(id).await?;
            println!("leadership transferred to {id}");
        }
        Command::Cluster => {
            let cluster = client.read_json("cluster").await?;
            println!("{}", serde_json::to_string_pretty(&cluster)?);
        }
        Command::StateDigest => {
            let digest = client.read_json("state_hash").await?;
            println!("{}", serde_json::to_string_pretty(&digest)?);
        }
        Command::Stats => {
            let stats = client.read_json("stats").await?;
            println!("{}", serde_json::to_string_pretty(&stats)?);
        }
        Command::PendingOutbox { limit } => {
            let records = client.pending_outbox(limit).await?;
            println!("{}", serde_json::to_string_pretty(&records)?);
        }
        Command::AssetId { code } => println!("{}", asset_id(&code)),
    }
    Ok(())
}

fn parse_status(value: &str) -> Result<DeliveryContractStatus> {
    match value.trim().to_ascii_lowercase().as_str() {
        "listed" => Ok(DeliveryContractStatus::Listed),
        "trading" => Ok(DeliveryContractStatus::Trading),
        "close_only" | "close-only" | "closeonly" => Ok(DeliveryContractStatus::CloseOnly),
        "expiry_halt" | "expiry-halt" => Ok(DeliveryContractStatus::ExpiryHalt),
        "settling" => Ok(DeliveryContractStatus::Settling),
        "settled" => Ok(DeliveryContractStatus::Settled),
        "delisted" => Ok(DeliveryContractStatus::Delisted),
        other => anyhow::bail!("unknown contract status {other:?}"),
    }
}

fn parse_fixed(value: &str) -> Result<Fixed> {
    value
        .parse()
        .with_context(|| format!("parse fixed value {value:?}"))
}

fn parse_asset(value: &str) -> u32 {
    if !value.is_empty() && value.chars().all(|character| character.is_ascii_digit()) {
        value.parse().unwrap_or_else(|_| asset_id(value))
    } else {
        asset_id(value)
    }
}
