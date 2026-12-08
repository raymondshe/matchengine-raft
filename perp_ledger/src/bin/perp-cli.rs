//! Small perp-ledger admin/read CLI for the V1 demo.
//!
//! `configure-instrument` is idempotent enough for a demo bootstrap: if the
//! instrument already exists it prints it and does not fail. Account/position
//! reads are JSON.

use anyhow::Context;
use anyhow::Result;
use clap::Parser;
use clap::Subcommand;
use matchengine_perp_ledger::client::PerpLedgerClient;
use matchengine_perp_ledger::types::FundingNotional;
use matchengine_perp_ledger::types::InstrumentSpec;
use matchengine_perp_ledger::types::MarginTier;
use matchengine_perp_ledger::types::PerpCommand;
use matchengine_perp_ledger::types::asset_id;
use matchengine_raft::order_book::Fixed;

#[derive(Parser, Debug)]
#[command(about = "Perp-ledger instrument/account/position admin CLI")]
struct Opt {
    /// Perp ledger API address (`host:port` or an `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7200", global = true)]
    perp_addr: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
#[allow(clippy::large_enum_variant)]
enum Command {
    /// Configure one linear instrument if it does not exist yet.
    ConfigureInstrument {
        #[arg(long, default_value_t = 1)]
        instrument: u32,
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
        #[arg(long, default_value = "0.01")]
        price_tick: String,
        #[arg(long, default_value = "0.0001")]
        qty_step: String,
        #[arg(long, default_value_t = 20)]
        max_leverage: u32,
        #[arg(long, default_value = "0")]
        maker_fee: String,
        #[arg(long, default_value = "0")]
        taker_fee: String,
        #[arg(long, default_value = "1000000")]
        max_position: String,
        #[arg(long, default_value = "100000")]
        max_order: String,
        #[arg(long, default_value = "0.01")]
        maintenance_margin: String,
        #[arg(long, default_value_t = 500)]
        price_band_bps: u32,
        #[arg(long, default_value_t = 1)]
        insurance_pool: u32,
    },
    /// Print one instrument as JSON.
    Instrument {
        #[arg(long, default_value_t = 1)]
        instrument: u32,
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
    /// Print one instrument's funding state as JSON.
    Funding {
        #[arg(long, default_value_t = 1)]
        instrument: u32,
    },
    /// Drive one funding epoch through the bounded sweep (admin/demo).
    FundingSettle {
        #[arg(long, default_value_t = 1)]
        instrument: u32,
        #[arg(long)]
        epoch: u64,
        /// Price-weighted cumulative index (quote per base).
        #[arg(long)]
        index: String,
        #[arg(long, default_value_t = 500)]
        chunk: u32,
    },
    /// Print crossed liquidation candidates at one mark as JSON.
    Liquidations {
        #[arg(long, default_value_t = 1)]
        instrument: u32,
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
        instrument: u32,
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
    /// Print non-terminal ADL/backstop auction orders for one instrument.
    RiskOrders {
        #[arg(long, default_value_t = 1)]
        instrument: u32,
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
    /// Resolve one engine sequence to its perp order as JSON.
    OrderBySequence {
        #[arg(long, default_value_t = 1)]
        target: u64,
        #[arg(long)]
        sequence: u64,
    },
    /// Print one perp order by ledger order id as JSON.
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
    let client = PerpLedgerClient::connect_lazy_uri(&opt.perp_addr)
        .with_context(|| format!("connect perp ledger {}", opt.perp_addr))?;
    match opt.command {
        Command::ConfigureInstrument {
            instrument,
            target,
            symbol_id,
            base,
            quote,
            price_tick,
            qty_step,
            max_leverage,
            maker_fee,
            taker_fee,
            max_position,
            max_order,
            maintenance_margin,
            price_band_bps,
            insurance_pool,
        } => {
            if let Some(existing) = client.instrument(instrument).await? {
                println!("{}", serde_json::to_string_pretty(&existing)?);
                return Ok(());
            }
            let quote_asset = asset_id(&quote);
            let spec = InstrumentSpec {
                instrument_id: instrument,
                target,
                symbol_id,
                base_asset: asset_id(&base),
                quote_asset,
                settlement_asset: quote_asset,
                price_tick: parse_fixed(&price_tick)?,
                qty_step: parse_fixed(&qty_step)?,
                max_leverage,
                margin_tiers: vec![MarginTier {
                    max_notional: Fixed::from_units(1_000_000_000),
                    max_leverage,
                    maintenance_margin_rate: parse_fixed(&maintenance_margin)?,
                }],
                funding_interval_ms: 8 * 60 * 60 * 1000,
                funding_notional: FundingNotional::Mark,
                funding_rate_cap: Fixed::from_units(1) / Fixed::from_units(100),
                interest_rate: Fixed::ZERO,
                liquidation_fee_rate: Fixed::ZERO,
                maker_fee_rate: parse_fixed(&maker_fee)?,
                taker_fee_rate: parse_fixed(&taker_fee)?,
                max_position: parse_fixed(&max_position)?,
                max_order: parse_fixed(&max_order)?,
                price_band_bps,
                insurance_pool,
                max_mark_age_ms: 5_000,
                max_mark_deviation_bps: 500,
            };
            let response = client
                .submit(&PerpCommand::ConfigureInstrument { spec })
                .await?;
            if !response.is_ok() {
                anyhow::bail!("configure instrument rejected: {:?}", response.outcome);
            }
            println!(
                "configured instrument={instrument} target={target} symbol={symbol_id} base={base} quote={quote} (quote_asset={quote_asset})"
            );
        }
        Command::Instrument { instrument } => {
            let instrument = client.instrument(instrument).await?;
            println!("{}", serde_json::to_string_pretty(&instrument)?);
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
        Command::Funding { instrument } => {
            let funding = client.funding(instrument).await?;
            println!("{}", serde_json::to_string_pretty(&funding)?);
        }
        Command::FundingSettle {
            instrument,
            epoch,
            index,
            chunk,
        } => {
            let index = parse_fixed(&index)?;
            let begin = client
                .begin_funding_sweep(instrument, epoch, index, 0)
                .await?;
            if !begin.is_ok() {
                anyhow::bail!("begin funding rejected: {:?}", begin.outcome);
            }
            let mut chunk_id = 1u64;
            loop {
                let response = client
                    .settle_funding_chunk(instrument, epoch, chunk_id, index, chunk)
                    .await?;
                match &response.outcome {
                    matchengine_perp_ledger::types::PerpOutcome::Funding { done: true, .. } => {
                        break;
                    }
                    matchengine_perp_ledger::types::PerpOutcome::Funding { .. } => {
                        chunk_id += 1;
                    }
                    other => anyhow::bail!("funding chunk rejected: {other:?}"),
                }
            }
            let end = client.end_funding_sweep(instrument, epoch).await?;
            println!("{}", serde_json::to_string_pretty(&end.outcome)?);
        }
        Command::Liquidations {
            instrument,
            mark,
            limit,
        } => {
            let risk = client
                .liquidations(instrument, parse_fixed(&mark)?, limit)
                .await?;
            println!("{}", serde_json::to_string_pretty(&risk)?);
        }
        Command::Liquidate {
            decision_id,
            user,
            instrument,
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
                        instrument,
                        position_seq,
                        parse_fixed(&volume)?,
                        mark_epoch,
                        parse_fixed(&mark)?,
                        "perp-cli",
                        "admin",
                    )
                    .await?
            } else {
                client
                    .start_liquidation(
                        decision_id,
                        user,
                        instrument,
                        position_seq,
                        parse_fixed(&volume)?,
                        mark_epoch,
                        parse_fixed(&mark)?,
                        "perp-cli",
                        "admin",
                    )
                    .await?
            };
            println!("{}", serde_json::to_string_pretty(&response.outcome)?);
        }
        Command::RiskOrders { instrument, limit } => {
            let orders = client.risk_orders(instrument, limit).await?;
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
