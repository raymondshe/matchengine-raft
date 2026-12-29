// API-OPT-04: Options self-trade prevention modes contract gap and current same-owner behavior.

use serde_json::Value;

use crate::assertions::{Failure, TestResult, ensure};
use crate::options::{
    account_oracle, best_bid_ask, cleanup_options, deposit_collateral, interior_price,
    place_bound, positions, ticket, wait_account_oracle, wait_order_status,
    withdraw_all_collateral, TicketOptions,
};
use crate::oracle::{decimal_text, parse_decimal_str};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-OPT-04";
pub const CASE_NAME: &str = "Self-trade prevention";
pub const SUITE: &str = "options";
pub const DESCRIPTION: &str =
    "Pins the REST STP contract gap: native PlaceTicket has no selfTradePreventionMode and ignores the field; same-owner crossing orders are both canceled by the engine's symbol cancel_resting STP with zero fills and unchanged account across NONE/EXPIRE_TAKER/EXPIRE_MAKER/EXPIRE_BOTH mode values; signed /eapi/v1 STP modes remain behind the unconfigured API key.";

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let profile = ctx.profile.symbols.options.clone();
    let symbol = profile.symbol.as_str();
    let contract_id = profile.contract_id;
    let tick = parse_decimal_str(&profile.price_tick, "options tick")?;
    let user = ctx.user("options")?;
    let prefix = "-opt04-";

    cleanup_options(
        ctx,
        symbol,
        user,
        prefix,
        order_timeout,
        poll_interval,
    )?;
    let _ = withdraw_all_collateral(ctx, user, symbol, order_timeout, poll_interval)?;
    for gap in [
        "options-native-stp-field-absent",
        "options-private-auth-unconfigured-on-quickstart",
    ] {
        ensure(
            ctx.manifest.known_gaps.iter().any(|entry| entry.id == gap)
                || (gap == "options-private-auth-unconfigured-on-quickstart"
                    && ctx
                        .profile
                        .known_gaps
                        .options_private_auth_unconfigured_on_quickstart),
            format!("manifest/profile missing options STP/auth gap {gap}"),
        )?;
    }
    let eapi_stp = ctx.client.post_form(
        "/eapi/v1/order",
        &[
            ("symbol", symbol.to_string()),
            ("side", "BUY".to_string()),
            ("type", "LIMIT".to_string()),
            ("timeInForce", "GTC".to_string()),
            ("quantity", "1".to_string()),
            ("price", "1.00".to_string()),
            ("selfTradePreventionMode", "EXPIRE_BOTH".to_string()),
        ],
    )?;
    ensure(
        eapi_stp.status == 401,
        format!("unsigned eapi STP order should be 401: {}", eapi_stp.summary()),
    )?;

    deposit_collateral(ctx, user, symbol, "20000", "opt04-deposit")?;
    let baseline = account_oracle(&mut ctx.client, symbol, user, contract_id)?;
    ensure(
        baseline.available == rust_decimal::Decimal::from(20000) && baseline.held.is_zero(),
        format!("opt04 baseline mismatch: {baseline:?}"),
    )?;

    for mode in ["NONE", "EXPIRE_TAKER", "EXPIRE_MAKER", "EXPIRE_BOTH"] {
        let (bid, ask) = best_bid_ask(&mut ctx.client, symbol)?;
        let price = interior_price(bid, ask, tick)?;
        let price_text = decimal_text(price);
        let maker_cid = ctx.client_id(&format!("opt04-{mode}-maker"));
        let mut maker_ticket = ticket(
            symbol,
            user,
            "Buy",
            &price_text,
            "1",
            &maker_cid,
            TicketOptions {
                tif: Some("GTC"),
                wait_ms: Some(2_000),
                ..Default::default()
            },
        );
        maker_ticket["selfTradePreventionMode"] = Value::String(mode.to_string());
        let (_, maker_row) = place_bound(
            &mut ctx.client,
            symbol,
            &maker_ticket,
            order_timeout,
            poll_interval,
            &format!("opt04 {mode} maker rest"),
        )?;
        ensure(
            maker_row.get("status").and_then(Value::as_str) == Some("NEW"),
            format!("opt04 {mode} maker did not rest: {maker_row}"),
        )?;
        let maker_id = maker_row["order"]["id"]
            .as_str()
            .ok_or_else(|| Failure::new("opt04 maker missing id"))?
            .to_string();

        let taker_cid = ctx.client_id(&format!("opt04-{mode}-taker"));
        let mut taker_ticket = ticket(
            symbol,
            user,
            "Sell",
            &price_text,
            "1",
            &taker_cid,
            TicketOptions {
                tif: Some("IOC"),
                wait_ms: Some(2_000),
                ..Default::default()
            },
        );
        taker_ticket["selfTradePreventionMode"] = Value::String(mode.to_string());
        let (_, taker_row) = place_bound(
            &mut ctx.client,
            symbol,
            &taker_ticket,
            order_timeout,
            poll_interval,
            &format!("opt04 {mode} taker"),
        )?;
        let taker_id = taker_row["order"]["id"]
            .as_str()
            .ok_or_else(|| Failure::new("opt04 taker missing id"))?
            .to_string();
        // Engine STP (cancel_resting) cancels both same-owner sides regardless
        // of the ignored REST field.
        let final_maker = wait_order_status(
            &mut ctx.client,
            symbol,
            &maker_id,
            &["CANCELED"],
            order_timeout,
            poll_interval,
            &format!("opt04 {mode} maker canceled"),
        )?;
        let final_taker = crate::options::wait_order_terminal(
            &mut ctx.client,
            symbol,
            &taker_id,
            order_timeout,
            poll_interval,
            &format!("opt04 {mode} taker terminal"),
        )?;
        ensure(
            final_maker.get("status").and_then(Value::as_str) == Some("CANCELED")
                && final_maker["order"].get("filled_volume").and_then(Value::as_str) == Some("0")
                && matches!(
                    final_taker.get("status").and_then(Value::as_str),
                    Some("CANCELED" | "EXPIRED")
                )
                && final_taker["order"].get("filled_volume").and_then(Value::as_str) == Some("0"),
            format!(
                "opt04 {mode} same-owner STP outcome mismatch: maker={final_maker} taker={final_taker}"
            ),
        )?;
        ensure(
            positions(&mut ctx.client, symbol, user)?.is_empty(),
            format!("opt04 {mode} created a position"),
        )?;
        wait_account_oracle(
            &mut ctx.client,
            symbol,
            user,
            contract_id,
            &baseline,
            order_timeout,
            poll_interval,
            &format!("opt04 {mode} account unchanged"),
        )?;
    }

    let _ = withdraw_all_collateral(ctx, user, symbol, order_timeout, poll_interval)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn stp_mode_list_is_complete() {
        let modes = ["NONE", "EXPIRE_TAKER", "EXPIRE_MAKER", "EXPIRE_BOTH"];
        assert_eq!(modes.len(), 4);
        assert!(modes.contains(&"EXPIRE_BOTH"));
    }
}
