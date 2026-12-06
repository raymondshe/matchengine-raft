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
    /// Print ledger stats as JSON.
    Stats,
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
        Command::Stats => {
            let stats = client.read_json("stats").await?;
            println!("{}", serde_json::to_string_pretty(&stats)?);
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
