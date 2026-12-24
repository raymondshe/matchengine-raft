//! Small options-ledger admin/read CLI for the V1 demo.
//!
//! `configure-contract` is idempotent enough for a demo bootstrap: if the
//! contract already exists it prints it and does not fail. Account/position
//! reads are JSON.

use anyhow::Context;
use anyhow::Result;
use clap::Parser;
use clap::Subcommand;
use matchengine_options_ledger::client::OptionLedgerClient;
use matchengine_options_ledger::dispatch::{EngineTarget, TargetClient};
use matchengine_options_ledger::types::ContractStatus;
use matchengine_options_ledger::types::ExerciseStyle;
use matchengine_options_ledger::types::MarginMode;
use matchengine_options_ledger::types::OptionCommand;
use matchengine_options_ledger::types::OptionContractSpec;
use matchengine_options_ledger::types::OptionRight;
use matchengine_options_ledger::types::OptionRiskCheckpoint;
use matchengine_options_ledger::types::OptionRiskPolicy;
use matchengine_options_ledger::types::OrderSide;
use matchengine_options_ledger::types::SettlementStyle;
use matchengine_options_ledger::types::asset_id;
use matchengine_raft::order_book::Fixed;
use matchengine_raft::store::MatchEngineRequest;

#[derive(Parser, Debug)]
#[command(about = "Option-ledger contract/account/position admin CLI")]
struct Opt {
    /// Option ledger API address (`host:port` or an `http://` URI).
    #[arg(long, default_value = "127.0.0.1:7200", global = true)]
    options_addr: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
#[allow(clippy::large_enum_variant)]
enum Command {
    /// Configure one option contract if it does not exist yet.
    ConfigureContract {
        #[arg(long, default_value_t = 1)]
        contract: u32,
        #[arg(long, default_value_t = 1)]
        target: u64,
        #[arg(long, default_value_t = 1)]
        symbol_id: u32,
        /// Underlying code (for example QQQ).
        #[arg(long)]
        underlying: String,
        /// Quote/settlement asset code (for example USD).
        #[arg(long)]
        quote: String,
        #[arg(long)]
        strike: String,
        /// `call` or `put`.
        #[arg(long, default_value = "call")]
        right: String,
        #[arg(long)]
        expiry_ts: u64,
        #[arg(long)]
        last_trade_ts: u64,
        #[arg(long)]
        settlement_ts: u64,
        /// Underlying units per contract (QQQ reference: 100).
        #[arg(long, default_value = "100")]
        contract_multiplier: String,
        #[arg(long, default_value = "0.01")]
        price_tick: String,
        #[arg(long, default_value = "1")]
        qty_step: String,
        #[arg(long, default_value = "1")]
        min_order: String,
        #[arg(long, default_value_t = 5)]
        max_leverage: u32,
        #[arg(long, default_value = "0")]
        maker_fee: String,
        #[arg(long, default_value = "0")]
        taker_fee: String,
        #[arg(long, default_value = "0")]
        exercise_fee: String,
        #[arg(long, default_value = "0")]
        settlement_fee: String,
        #[arg(long, default_value = "10000")]
        max_position: String,
        #[arg(long, default_value = "1000")]
        max_order: String,
        #[arg(long, default_value = "1000")]
        max_exercise: String,
        #[arg(long, default_value_t = 500)]
        price_band_bps: u32,
        #[arg(long, default_value_t = 1)]
        insurance_pool: u32,
    },
    /// Print one contract as JSON.
    Contract {
        #[arg(long, default_value_t = 1)]
        contract: u32,
    },
    /// Change one or more contracts' lifecycle status (admin/demo).
    SetStatus {
        /// Comma-separated contract ids.
        #[arg(long, value_delimiter = ',')]
        contracts: Vec<u32>,
        /// draft, listed, trading, close_only, expiry_halt, settling, settled, delisted
        #[arg(long)]
        status: String,
    },
    /// Correct a non-terminal contract's expiry session schedule in place.
    RescheduleContract {
        #[arg(long, default_value_t = 1)]
        contract: u32,
        #[arg(long)]
        expiry_ts: u64,
        #[arg(long)]
        last_trade_ts: u64,
        #[arg(long)]
        settlement_ts: u64,
    },
    /// Administratively close a contract for chain rotation: expire working
    /// orders, release their holds, settle all open positions at the supplied
    /// price (or a fresh replicated checkpoint), release short margin and
    /// delist the contract.
    AdminClose {
        #[arg(long, default_value_t = 1)]
        contract: u32,
        /// Underlying settlement price; omit to use the fresh replicated risk
        /// checkpoint underlying price.
        #[arg(long)]
        price: Option<String>,
        /// Replicated freshness tick; 0 uses the current time.
        #[arg(long, default_value_t = 0)]
        now_ms: u64,
        #[arg(long, default_value = "admin chain close")]
        reason: String,
    },
    /// Print one account as JSON.
    Account {
        #[arg(long)]
        user: u64,
        /// Asset code (for example USD) or a numeric asset id.
        #[arg(long)]
        asset: String,
    },
    /// Print one user's positions as JSON.
    Positions {
        #[arg(long)]
        user: u64,
    },
    /// Print one account's margin risk as JSON.
    Risk {
        #[arg(long)]
        user: u64,
        #[arg(long, default_value_t = 1)]
        contract: u32,
    },
    /// Quote the premium/margin requirement for a prospective order.
    Quote {
        #[arg(long)]
        user: u64,
        #[arg(long, default_value_t = 1)]
        contract: u32,
        /// `buy` or `sell`.
        #[arg(long)]
        side: String,
        #[arg(long)]
        price: String,
        #[arg(long)]
        volume: String,
        #[arg(long, default_value_t = false)]
        reduce_only: bool,
        /// `standard` or `market_maker`.
        #[arg(long, default_value = "standard")]
        margin_mode: String,
        #[arg(long, default_value_t = 0)]
        leverage: u32,
        #[arg(long)]
        now_ms: u64,
    },
    /// Print one contract's replicated mark as JSON.
    Mark {
        #[arg(long, default_value_t = 1)]
        contract: u32,
    },
    /// Print one contract's settlement record as JSON.
    Settlement {
        #[arg(long, default_value_t = 1)]
        contract: u32,
    },
    /// Print one user's settlement record for a contract as JSON.
    SettlementRecord {
        #[arg(long, default_value_t = 1)]
        contract: u32,
        #[arg(long)]
        user: u64,
    },
    /// Print one user's settlement history as JSON.
    Settlements {
        #[arg(long)]
        user: u64,
    },
    /// Install the replicated risk policy for one underlying.
    SetRiskPolicy {
        #[arg(long)]
        underlying: String,
        #[arg(long, default_value_t = 5)]
        max_leverage_standard: u32,
        #[arg(long, default_value_t = 8)]
        max_leverage_market_maker: u32,
        #[arg(long, default_value = "0.05")]
        im_floor_rate: String,
        #[arg(long, default_value = "0.03")]
        mm_floor_rate: String,
        #[arg(long, default_value = "1")]
        im_buffer: String,
        #[arg(long, default_value = "1")]
        mm_buffer: String,
        #[arg(long, default_value = "0")]
        max_short_notional_per_account: String,
        #[arg(long, default_value = "0")]
        max_short_contracts_per_contract: String,
        #[arg(long, default_value = "0")]
        max_open_interest_per_contract: String,
        #[arg(long, default_value = "0.5")]
        close_only_health: String,
        #[arg(long, default_value = "0.2")]
        liquidation_health: String,
        #[arg(long, default_value = "0")]
        liquidation_penalty: String,
        #[arg(long, default_value_t = 5_000)]
        max_risk_age_ms: u64,
    },
    /// Publish one replicated risk checkpoint from a JSON file.
    SetRiskCheckpoint {
        #[arg(long)]
        file: std::path::PathBuf,
    },
    /// Settle one expired contract's in-the-money positions.
    SettleExpiry {
        #[arg(long, default_value_t = 1)]
        contract: u32,
        #[arg(long)]
        epoch: u64,
        #[arg(long)]
        settlement_price: String,
        #[arg(long)]
        settlement_ts: u64,
        #[arg(long, default_value = "cli")]
        evidence: String,
        /// Positions per entry; 0 settles the whole book in one apply.
        #[arg(long, default_value_t = 0)]
        max_positions: u32,
    },
    /// Force-close one short position through the replicated liquidation waterfall.
    Liquidate {
        #[arg(long)]
        decision_id: u128,
        #[arg(long)]
        user: u64,
        #[arg(long, default_value_t = 1)]
        contract: u32,
        #[arg(long, default_value_t = 0)]
        position_seq: u64,
        #[arg(long)]
        mark_epoch: u64,
        #[arg(long)]
        execution_price: String,
        #[arg(long, default_value = "operator liquidation")]
        reason: String,
        #[arg(long, default_value = "cli")]
        evidence: String,
        /// Replicated freshness tick; 0 uses the current wall clock.
        #[arg(long, default_value_t = 0)]
        now_ms: u64,
    },
    /// Print one frozen liquidation decision as JSON.
    Liquidation {
        #[arg(long)]
        decision_id: u128,
    },
    /// List a user's frozen liquidation decisions as JSON.
    Liquidations {
        #[arg(long)]
        user: u64,
        #[arg(long, default_value_t = 64)]
        limit: usize,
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
    /// Resolve one engine sequence to its option order as JSON.
    OrderBySequence {
        #[arg(long, default_value_t = 1)]
        target: u64,
        #[arg(long)]
        sequence: u64,
    },
    /// Print one option order by ledger order id as JSON.
    Order {
        #[arg(long)]
        order_id: u128,
    },
    /// Cancel one resting engine order through the gRPC MatchEngineApi.
    /// Recovery helper for shards with `httpWrites: false` (the HTTP
    /// `/write_batch` route is disabled there).
    CancelEngineOrder {
        /// Engine HTTP address (`host:port` or `http://...`); port + 1000 is gRPC.
        #[arg(long)]
        engine: String,
        /// Raft id hint for the engine target (leader redirects still apply).
        #[arg(long, default_value_t = 0)]
        engine_id: u64,
        /// Resting order JSON from engine `/read orderbook_order:<sequence>`,
        /// or `-` to read it from stdin.
        #[arg(long)]
        order: String,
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
    let client = OptionLedgerClient::connect_lazy_uri(&opt.options_addr)
        .with_context(|| format!("connect option ledger {}", opt.options_addr))?;
    match opt.command {
        Command::ConfigureContract {
            contract,
            target,
            symbol_id,
            underlying,
            quote,
            strike,
            right,
            expiry_ts,
            last_trade_ts,
            settlement_ts,
            contract_multiplier,
            price_tick,
            qty_step,
            min_order,
            max_leverage,
            maker_fee,
            taker_fee,
            exercise_fee,
            settlement_fee,
            max_position,
            max_order,
            max_exercise,
            price_band_bps,
            insurance_pool,
        } => {
            if let Some(existing) = client.contract(contract).await? {
                println!("{}", serde_json::to_string_pretty(&existing)?);
                return Ok(());
            }
            let quote_asset = asset_id(&quote);
            let spec = OptionContractSpec {
                contract_id: contract,
                target,
                symbol_id,
                underlying_id: asset_id(&underlying),
                contract_multiplier: parse_fixed(&contract_multiplier)?,
                quote_asset,
                settlement_asset: quote_asset,
                premium_asset: quote_asset,
                expiry_ts,
                last_trade_ts,
                settlement_ts,
                strike: parse_fixed(&strike)?,
                right: parse_right(&right)?,
                exercise_style: ExerciseStyle::European,
                settlement_style: SettlementStyle::Cash,
                price_tick: parse_fixed(&price_tick)?,
                qty_step: parse_fixed(&qty_step)?,
                min_order: parse_fixed(&min_order)?,
                max_order: parse_fixed(&max_order)?,
                max_position: parse_fixed(&max_position)?,
                max_exercise: parse_fixed(&max_exercise)?,
                status: matchengine_options_ledger::types::ContractStatus::Trading,
                auto_exercise: true,
                price_band_bps,
                max_leverage,
                margin_tiers: Vec::new(),
                maker_fee_rate: parse_fixed(&maker_fee)?,
                taker_fee_rate: parse_fixed(&taker_fee)?,
                exercise_fee_rate: parse_fixed(&exercise_fee)?,
                settlement_fee_rate: parse_fixed(&settlement_fee)?,
                insurance_pool,
            };
            let response = client
                .submit(&OptionCommand::ConfigureContract { spec })
                .await?;
            if !response.is_ok() {
                anyhow::bail!("configure contract rejected: {:?}", response.outcome);
            }
            println!(
                "configured contract={contract} target={target} symbol={symbol_id} underlying={underlying} quote={quote} (quote_asset={quote_asset})"
            );
        }
        Command::Contract { contract } => {
            let contract = client.contract(contract).await?;
            println!("{}", serde_json::to_string_pretty(&contract)?);
        }
        Command::SetStatus { contracts, status } => {
            let status = parse_contract_status(&status)?;
            for contract in contracts {
                let response = client
                    .submit(&OptionCommand::SetContractStatus { contract, status })
                    .await?;
                if !response.is_ok() {
                    anyhow::bail!(
                        "set status rejected for contract {contract}: {:?}",
                        response.outcome
                    );
                }
                println!("contract {contract} -> {}", status.as_str());
            }
        }
        Command::RescheduleContract {
            contract,
            expiry_ts,
            last_trade_ts,
            settlement_ts,
        } => {
            let response = client
                .reschedule_contract(contract, expiry_ts, last_trade_ts, settlement_ts)
                .await?;
            if !response.is_ok() {
                anyhow::bail!(
                    "reschedule rejected for contract {contract}: {:?}",
                    response.outcome
                );
            }
            println!("{}", serde_json::to_string_pretty(&response.outcome)?);
        }
        Command::AdminClose {
            contract,
            price,
            now_ms,
            reason,
        } => {
            let now_ms = if now_ms == 0 {
                matchengine_options_ledger::bridge::now_ms()
            } else {
                now_ms
            };
            let price = price
                .as_deref()
                .map(parse_fixed)
                .transpose()?
                .unwrap_or(Fixed::ZERO);
            let response = client
                .admin_close_contract(contract, price, now_ms, &reason)
                .await?;
            if !response.is_ok() {
                anyhow::bail!(
                    "admin close rejected for contract {contract}: {:?}",
                    response.outcome
                );
            }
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
        Command::Risk { user, contract } => {
            let risk = client.risk(user, contract).await?;
            println!("{}", serde_json::to_string_pretty(&risk)?);
        }
        Command::Quote {
            user,
            contract,
            side,
            price,
            volume,
            reduce_only,
            margin_mode,
            leverage,
            now_ms,
        } => {
            let quote = client
                .margin_quote(
                    user,
                    contract,
                    parse_side(&side)?,
                    parse_fixed(&price)?,
                    parse_fixed(&volume)?,
                    reduce_only,
                    parse_margin_mode(&margin_mode)?,
                    leverage,
                    now_ms,
                )
                .await?;
            println!("{}", serde_json::to_string_pretty(&quote)?);
        }
        Command::Mark { contract } => {
            let mark = client.mark(contract).await?;
            println!("{}", serde_json::to_string_pretty(&mark)?);
        }
        Command::Settlement { contract } => {
            let settlement = client.settlement(contract).await?;
            println!("{}", serde_json::to_string_pretty(&settlement)?);
        }
        Command::SettlementRecord { contract, user } => {
            let record = client.settlement_record(contract, user).await?;
            println!("{}", serde_json::to_string_pretty(&record)?);
        }
        Command::Settlements { user } => {
            let records = client.settlements_for_user(user).await?;
            println!("{}", serde_json::to_string_pretty(&records)?);
        }
        Command::SetRiskPolicy {
            underlying,
            max_leverage_standard,
            max_leverage_market_maker,
            im_floor_rate,
            mm_floor_rate,
            im_buffer,
            mm_buffer,
            max_short_notional_per_account,
            max_short_contracts_per_contract,
            max_open_interest_per_contract,
            close_only_health,
            liquidation_health,
            liquidation_penalty,
            max_risk_age_ms,
        } => {
            let policy = OptionRiskPolicy {
                underlying_id: asset_id(&underlying),
                max_leverage_standard,
                max_leverage_market_maker,
                im_floor_rate: parse_fixed(&im_floor_rate)?,
                mm_floor_rate: parse_fixed(&mm_floor_rate)?,
                im_buffer: parse_fixed(&im_buffer)?,
                mm_buffer: parse_fixed(&mm_buffer)?,
                max_short_notional_per_account: parse_fixed(&max_short_notional_per_account)?,
                max_short_contracts_per_contract: parse_fixed(&max_short_contracts_per_contract)?,
                max_open_interest_per_contract: parse_fixed(&max_open_interest_per_contract)?,
                close_only_health: parse_fixed(&close_only_health)?,
                liquidation_health: parse_fixed(&liquidation_health)?,
                liquidation_penalty: parse_fixed(&liquidation_penalty)?,
                max_risk_age_ms,
            };
            let response = client
                .submit(&OptionCommand::SetRiskPolicy { policy })
                .await?;
            println!("{}", serde_json::to_string_pretty(&response.outcome)?);
        }
        Command::SetRiskCheckpoint { file } => {
            let raw = std::fs::read(&file)
                .with_context(|| format!("read risk checkpoint {}", file.display()))?;
            let checkpoint: OptionRiskCheckpoint = serde_json::from_slice(&raw)
                .with_context(|| format!("parse risk checkpoint {}", file.display()))?;
            let response = client
                .submit(&OptionCommand::SetRiskCheckpoint { checkpoint })
                .await?;
            println!("{}", serde_json::to_string_pretty(&response.outcome)?);
        }
        Command::SettleExpiry {
            contract,
            epoch,
            settlement_price,
            settlement_ts,
            evidence,
            max_positions,
        } => {
            let response = client
                .submit(&OptionCommand::SettleExpiryBatch {
                    contract,
                    epoch,
                    settlement_price: parse_fixed(&settlement_price)?,
                    settlement_ts,
                    evidence,
                    max_positions,
                })
                .await?;
            println!("{}", serde_json::to_string_pretty(&response.outcome)?);
        }
        Command::Liquidate {
            decision_id,
            user,
            contract,
            position_seq,
            mark_epoch,
            execution_price,
            reason,
            evidence,
            now_ms,
        } => {
            let now_ms = if now_ms == 0 {
                matchengine_options_ledger::bridge::now_ms()
            } else {
                now_ms
            };
            let response = client
                .submit(&OptionCommand::LiquidateOptionPosition {
                    decision_id,
                    user,
                    contract,
                    position_seq,
                    mark_epoch,
                    execution_price: parse_fixed(&execution_price)?,
                    reason,
                    evidence,
                    now_ms,
                })
                .await?;
            println!("{}", serde_json::to_string_pretty(&response.outcome)?);
        }
        Command::Liquidation { decision_id } => {
            let record = client.liquidation(decision_id).await?;
            println!("{}", serde_json::to_string_pretty(&record)?);
        }
        Command::Liquidations { user, limit } => {
            let records = client.liquidations_for_user(user, limit).await?;
            println!("{}", serde_json::to_string_pretty(&records)?);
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
        Command::CancelEngineOrder {
            engine,
            engine_id,
            order,
        } => {
            let raw = if order == "-" {
                let mut buffer = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut buffer)?;
                buffer
            } else {
                order
            };
            let order: matchengine_raft::order_book::Order = serde_json::from_str(&raw)
                .with_context(|| "parse --order JSON from engine /read orderbook_order:<seq>")?;
            let mut engine_client = TargetClient::new(EngineTarget {
                http_addr: engine,
                engine_id,
            })?;
            let cancel_key = format!(
                "options-admin-cancel:{}:{}",
                order.symbol_id, order.sequence
            );
            let request = MatchEngineRequest::Cancel {
                order,
                client_request_id: Some(cancel_key),
            };
            let result = engine_client.write(&request).await?;
            println!("{}", serde_json::to_string_pretty(&result.response)?);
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

fn parse_contract_status(value: &str) -> Result<ContractStatus> {
    match value.to_ascii_lowercase().as_str() {
        "draft" => Ok(ContractStatus::Draft),
        "listed" => Ok(ContractStatus::Listed),
        "trading" => Ok(ContractStatus::Trading),
        "close_only" | "close-only" => Ok(ContractStatus::CloseOnly),
        "expiry_halt" | "expiry-halt" => Ok(ContractStatus::ExpiryHalt),
        "settling" => Ok(ContractStatus::Settling),
        "settled" => Ok(ContractStatus::Settled),
        "delisted" => Ok(ContractStatus::Delisted),
        other => anyhow::bail!("invalid contract status {other:?}"),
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

fn parse_right(value: &str) -> Result<OptionRight> {
    match value.to_ascii_lowercase().as_str() {
        "call" | "c" => Ok(OptionRight::Call),
        "put" | "p" => Ok(OptionRight::Put),
        _ => anyhow::bail!("right must be call or put"),
    }
}

fn parse_side(value: &str) -> Result<OrderSide> {
    match value.to_ascii_lowercase().as_str() {
        "buy" | "b" => Ok(OrderSide::Buy),
        "sell" | "s" => Ok(OrderSide::Sell),
        _ => anyhow::bail!("side must be buy or sell"),
    }
}

fn parse_margin_mode(value: &str) -> Result<MarginMode> {
    match value.to_ascii_lowercase().as_str() {
        "standard" => Ok(MarginMode::Standard),
        "market_maker" | "market-maker" | "mm" => Ok(MarginMode::MarketMaker),
        _ => anyhow::bail!("margin mode must be standard or market_maker"),
    }
}
