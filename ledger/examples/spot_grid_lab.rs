//! Live GBP/USD spot grid demo against an OrbStack spot ledger cell.
//!
//! Usage: `cargo run --example spot_grid_lab -- 127.0.0.1:7110`
//! Port-forward first: `kubectl -n match-quickstart port-forward svc/quick-spot-ledger-1 17110:7110`.
//!
//! Submits `SetGridPolicy`, creates a spot grid on the existing `gbpusd` target
//! (GBP/USD assets, symbol id 1), performs live add/take funds, then fences it
//! with a take-profit observation.

use matchengine_grid_core::SCALE;
use matchengine_ledger::client::LedgerClient;
use matchengine_ledger::grid::{GridParams, GridRisk, TRANSFER_ADD, TRANSFER_TAKE};
use matchengine_ledger::types::{LedgerCommand, LedgerOutcome, TargetId, UserId, asset_id};
use matchengine_raft::order_book::Fixed;

fn fx(units: i128) -> i128 {
    units * SCALE
}

/// 1.29800 / 1.30200 / 1.30000 expressed at the GBP/USD 0.00001 tick.
fn price(value5: i128) -> Fixed {
    Fixed::from_raw(value5 * SCALE / 100_000)
}

async fn submit(
    client: &mut LedgerClient,
    label: &str,
    cmd: LedgerCommand,
) -> anyhow::Result<matchengine_ledger::types::LedgerResponse> {
    let response = client.submit(&cmd).await?;
    println!(
        "{label}: seq={} outcome={:?}",
        response.seq, response.outcome
    );
    if matches!(response.outcome, LedgerOutcome::Rejected { .. }) {
        anyhow::bail!("{label} was rejected");
    }
    Ok(response)
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let addr = std::env::args()
        .nth(1)
        .unwrap_or_else(|| "127.0.0.1:7100".to_string());
    let mut client = LedgerClient::connect(addr.parse()?).await?;
    let user: UserId = 1000;
    let target: TargetId = 1; // gbpusd engine target
    let gbp = asset_id("GBP");
    let usd = asset_id("USD");

    submit(
        &mut client,
        "enable grid policy",
        LedgerCommand::SetGridPolicy {
            enabled: true,
            max_grids_per_user: 10,
            max_children_per_grid: 200,
            max_active_grids: 10_000,
        },
    )
    .await?;

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis();
    submit(
        &mut client,
        "deposit GBP",
        LedgerCommand::Deposit {
            user,
            asset: gbp,
            amount: Fixed::from_raw(fx(1_000)),
            external_ref: now * 2,
        },
    )
    .await?;
    submit(
        &mut client,
        "deposit USD",
        LedgerCommand::Deposit {
            user,
            asset: usd,
            amount: Fixed::from_raw(fx(2_000)),
            external_ref: now * 2 + 1,
        },
    )
    .await?;

    let params = GridParams {
        product: 0, // spot
        mode: 0,    // long inventory
        lower_price: price(129_800).raw(),
        upper_price: price(130_200).raw(),
        grid_count: 8,
        spacing: 0,                           // arithmetic
        quantity_per_grid: SCALE * 769 / 100, // 7.69 GBP
        leverage: 1,
        initial_position: 0,
        base_asset: gbp,
        quote_asset: usd,
        margin_asset: usd,
        price_tick: SCALE / 100_000, // 0.00001
        qty_step: SCALE / 100,       // 0.01
        transfer_step: SCALE / 100,
        min_qty: SCALE / 100,
        max_grid_count: 200,
        allow_short: false,
        allow_cross_zero: false,
        max_leverage: 1,
        fee_buffer_bps: 2,
        initial_margin_rate_bps: 0,
        min_health_buffer: 0,
    };
    let created = submit(
        &mut client,
        "create GBP/USD spot grid",
        LedgerCommand::CreateGrid {
            client_strategy_id: format!("gbpusd-grid-{now}"),
            user,
            target,
            symbol_id: 1,
            params,
            risk: GridRisk::default(),
            reference_price: Some(price(130_000)),
            trigger: None,
            created_ts_ms: now as u64,
        },
    )
    .await?;
    let LedgerOutcome::Grid {
        strategy_id,
        revision,
    } = created.outcome
    else {
        anyhow::bail!("unexpected create outcome");
    };

    for (label, direction, amount, key) in [
        ("add 10 USD", TRANSFER_ADD, fx(10), "spot-add-1"),
        ("take 5 USD", TRANSFER_TAKE, fx(5), "spot-take-1"),
    ] {
        submit(
            &mut client,
            label,
            LedgerCommand::TransferStrategyFund {
                user,
                strategy_id,
                direction,
                asset: usd,
                amount: Fixed::from_raw(amount),
                client_transfer_id: key.to_string(),
                expected_revision: Some(revision),
            },
        )
        .await?;
    }

    submit(
        &mut client,
        "take-profit fence @ 1.30100",
        LedgerCommand::ApplyGridObservation {
            user,
            strategy_id,
            decision_id: now as u64,
            epoch: now as u64 + 1,
            revision,
            kind: 1, // TakeProfit
            price: price(130_100),
            source: 0,
        },
    )
    .await?;
    println!("GBP/USD spot grid {strategy_id} live on {addr}");
    Ok(())
}
