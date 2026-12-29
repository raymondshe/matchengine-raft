// API-OPT-05: Options position lifecycle, account views and underlying aggregation.

use rust_decimal::Decimal;
use serde_json::Value;

use crate::assertions::{
    Failure, TestResult, ensure, expect_shared_error, require_json_object,
};
use crate::fixtures::isolation_user;
use crate::flows::value_decimal;
use crate::options::{
    account, account_numbers, account_oracle, account_underlying, best_bid_ask, cleanup_options,
    deposit_collateral, interior_price, margin, next_interior_tick, overview, place_bound,
    positions, positions_underlying, state, ticket, wait_account_oracle, wait_order_status,
    withdraw_all_collateral, TicketOptions,
};
use crate::oracle::{
    OptionAccountOracle, OptionPositionOracle, decimal_text, fixed_raw_mul, option_apply_fill,
    parse_decimal_str,
};
use crate::stack::TestContext;

pub const CASE_ID: &str = "API-OPT-05";
pub const CASE_NAME: &str = "Position lifecycle and account views";
pub const SUITE: &str = "options";
pub const DESCRIPTION: &str =
    "Long open/add, reduce-only partial close and full close, then short open/add, reduce-only partial close and full close with exact signed size/average entry/premium/margin/realized PnL and cash accounting; /account, /positions, /overview, /state and margin agreement; eapi private views auth gap; underlying-wide aggregation and symbol filters across call and put contracts.";

fn normalize(mut oracle: OptionAccountOracle) -> OptionAccountOracle {
    if oracle.position.size.is_zero() && oracle.position.margin.is_zero() {
        oracle.position = OptionPositionOracle::default();
    }
    oracle
}

fn row_matches_position(row: &Value, expected: &OptionPositionOracle) -> TestResult<bool> {
    let position = row
        .get("position")
        .ok_or_else(|| Failure::new(format!("options position row missing position: {row}")))?;
    Ok(value_decimal(position, "size")? == expected.size
        && value_decimal(position, "entry_price")? == expected.entry_price
        && value_decimal(position, "margin")? == expected.margin
        && value_decimal(position, "realized_pnl")? == expected.realized_pnl)
}

fn assert_views(
    ctx: &mut TestContext,
    symbol: &str,
    contract_id: u64,
    user: u64,
    expected: &OptionAccountOracle,
) -> TestResult<()> {
    let open_rows = positions(&mut ctx.client, symbol, user)?;
    if expected.position.size.is_zero() {
        ensure(
            open_rows.is_empty(),
            format!("options positions should be empty flat: {open_rows:?}"),
        )?;
    } else {
        let row = open_rows
            .iter()
            .find(|row| {
                row.get("position")
                    .and_then(|position| position.get("contract"))
                    .and_then(Value::as_u64)
                    == Some(contract_id)
            })
            .ok_or_else(|| Failure::new(format!("options positions missing contract {contract_id}: {open_rows:?}")))?;
        ensure(
            row_matches_position(row, &expected.position)?,
            format!("options positions row mismatch: row={row} expected={:?}", expected.position),
        )?;
    }
    let overview_body = overview(&mut ctx.client, symbol, user)?;
    let overview = overview_body
        .get("overview")
        .ok_or_else(|| Failure::new(format!("options overview missing overview: {overview_body}")))?;
    let (ov_available, ov_held) =
        account_numbers(&Value::Object(overview.as_object().cloned().unwrap_or_default()))?;
    ensure(
        ov_available == expected.available && ov_held == expected.held,
        format!("options overview account mismatch: {overview} expected={expected:?}"),
    )?;
    let ov_positions = overview
        .get("positions")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new("options overview missing positions"))?;
    if expected.position.size.is_zero() {
        ensure(ov_positions.is_empty(), "options overview positions not empty flat")?;
    } else {
        ensure(
            ov_positions
                .iter()
                .any(|row| row_matches_position(row, &expected.position).unwrap_or(false)),
            format!("options overview positions mismatch: {ov_positions:?}"),
        )?;
    }
    let state_body = state(&mut ctx.client, symbol, user)?;
    let state_view = state_body
        .get("state")
        .ok_or_else(|| Failure::new(format!("options state missing state block: {state_body}")))?;
    let (st_available, st_held) =
        account_numbers(&Value::Object(state_view.as_object().cloned().unwrap_or_default()))?;
    ensure(
        st_available == expected.available && st_held == expected.held,
        format!("options state account mismatch: {state_view} expected={expected:?}"),
    )?;
    let st_positions = state_view
        .get("positions")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::new("options state missing positions"))?;
    if expected.position.size.is_zero() {
        ensure(st_positions.is_empty(), "options state positions not empty flat")?;
    } else {
        ensure(
            st_positions
                .iter()
                .any(|row| row_matches_position(row, &expected.position).unwrap_or(false)),
            format!("options state positions mismatch: {st_positions:?}"),
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn fill_pair(
    ctx: &mut TestContext,
    symbol: &str,
    main: u64,
    other: u64,
    main_side: &str,
    other_side: &str,
    main_reduce: bool,
    other_reduce: bool,
    volume: Decimal,
    timeout: std::time::Duration,
    interval: std::time::Duration,
    label: &str,
) -> TestResult<(Decimal, Value, Value)> {
    fill_pair_with_avoid(
        ctx, symbol, main, other, main_side, other_side, main_reduce, other_reduce, volume,
        timeout, interval, label, None,
    )
}

#[allow(clippy::too_many_arguments)]
fn fill_pair_with_avoid(
    ctx: &mut TestContext,
    symbol: &str,
    main: u64,
    other: u64,
    main_side: &str,
    other_side: &str,
    main_reduce: bool,
    other_reduce: bool,
    volume: Decimal,
    timeout: std::time::Duration,
    interval: std::time::Duration,
    label: &str,
    avoid: Option<Decimal>,
) -> TestResult<(Decimal, Value, Value)> {
    let (bid, ask) = best_bid_ask(&mut ctx.client, symbol)?;
    let tick = parse_decimal_str("0.01", "tick")?;
    let mut price = interior_price(bid, ask, tick)?;
    if avoid == Some(price) {
        price = next_interior_tick(price, bid, ask, tick)?;
    }
    let price_text = decimal_text(price);
    let volume_text = decimal_text(volume);
    let main_cid = ctx.client_id(&format!("opt05-{label}-main"));
    let main_ticket = ticket(
        symbol,
        main,
        main_side,
        &price_text,
        &volume_text,
        &main_cid,
        TicketOptions {
            tif: Some("GTC"),
            reduce_only: main_reduce,
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, main_row) = place_bound(
        &mut ctx.client,
        symbol,
        &main_ticket,
        timeout,
        interval,
        &format!("opt05 {label} main rest"),
    )?;
    let main_id = main_row["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("opt05 main order missing id"))?
        .to_string();
    let other_cid = ctx.client_id(&format!("opt05-{label}-other"));
    let other_ticket = ticket(
        symbol,
        other,
        other_side,
        &price_text,
        &volume_text,
        &other_cid,
        TicketOptions {
            tif: Some("IOC"),
            reduce_only: other_reduce,
            wait_ms: Some(2_000),
            ..Default::default()
        },
    );
    let (_, other_row) = place_bound(
        &mut ctx.client,
        symbol,
        &other_ticket,
        timeout,
        interval,
        &format!("opt05 {label} other IOC"),
    )?;
    let other_id = other_row["order"]["id"]
        .as_str()
        .ok_or_else(|| Failure::new("opt05 other order missing id"))?
        .to_string();
    let main_final = wait_order_status(
        &mut ctx.client,
        symbol,
        &main_id,
        &["FILLED"],
        timeout,
        interval,
        &format!("opt05 {label} main filled"),
    )?;
    let other_final = wait_order_status(
        &mut ctx.client,
        symbol,
        &other_id,
        &["FILLED"],
        timeout,
        interval,
        &format!("opt05 {label} other filled"),
    )?;
    Ok((price, main_final, other_final))
}

pub fn run(ctx: &mut TestContext) -> TestResult<()> {
    let order_timeout = ctx.timing().order_timeout();
    let poll_interval = ctx.timing().poll_interval();
    let profile = ctx.profile.symbols.options.clone();
    let symbol = profile.symbol.as_str();
    let put_symbol = profile.put_symbol.as_str();
    let contract_id = profile.contract_id;
    let put_contract_id = contract_id + 1;
    let multiplier = parse_decimal_str(&profile.multiplier, "options multiplier")?;
    let taker_rate = parse_decimal_str(&profile.taker_fee_rate, "options taker rate")?;
    let user = ctx.user("options")?;
    let other = isolation_user(ctx, &[("USD", "1000000")])?;
    let prefix = "-opt05-";

    for uid in [user, other] {
        for cleanup_symbol in [symbol, put_symbol] {
            cleanup_options(
                ctx,
                cleanup_symbol,
                uid,
                prefix,
                order_timeout,
                poll_interval,
            )?;
        }
        let _ = withdraw_all_collateral(ctx, uid, symbol, order_timeout, poll_interval)?;
    }
    ensure(
        ctx.profile.known_gaps.options_private_auth_unconfigured_on_quickstart
            || ctx.eapi_credentials().is_some(),
        "options private auth expectation mismatch",
    )?;
    for path in [
        format!("/eapi/v1/position?symbol={symbol}"),
        format!("/eapi/v1/marginAccount?symbol={symbol}"),
        format!("/eapi/v1/userTrades?symbol={symbol}"),
    ] {
        let response = ctx.client.get(&path, &[])?;
        expect_shared_error(&response, 401, -2014, "bad_api_key", None)?;
    }

    deposit_collateral(ctx, user, symbol, "60000", "opt05-user-deposit")?;
    deposit_collateral(ctx, other, symbol, "60000", "opt05-other-deposit")?;
    let base_user = account_oracle(&mut ctx.client, symbol, user, contract_id)?;
    let base_other = account_oracle(&mut ctx.client, symbol, other, contract_id)?;
    ensure(
        base_user.available == Decimal::from(60000)
            && base_other.available == Decimal::from(60000)
            && base_user.held.is_zero()
            && base_other.held.is_zero(),
        format!("opt05 baseline mismatch: user={base_user:?} other={base_other:?}"),
    )?;
    let mut main_oracle = base_user;
    let mut other_oracle = base_other;

    // ------------------------------------------------------------ long lifecycle
    let (p1, main_row, other_row) = fill_pair(
        ctx,
        symbol,
        user,
        other,
        "Buy",
        "Sell",
        false,
        false,
        Decimal::ONE,
        order_timeout,
        poll_interval,
        "long-open",
    )?;
    let prem1 = fixed_raw_mul(fixed_raw_mul(p1, multiplier)?, Decimal::ONE)?;
    let fee_other1 = fixed_raw_mul(prem1, taker_rate)?;
    let im_other = value_decimal(&other_row["order"], "im_per_contract")?;
    main_oracle = option_apply_fill(
        main_oracle,
        Decimal::ONE,
        p1,
        multiplier,
        Decimal::ZERO,
        Decimal::ZERO,
    )?;
    other_oracle = option_apply_fill(
        other_oracle,
        Decimal::from(-1),
        p1,
        multiplier,
        fee_other1,
        im_other,
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &main_oracle,
        order_timeout,
        poll_interval,
        "opt05 long open user",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        other,
        contract_id,
        &other_oracle,
        order_timeout,
        poll_interval,
        "opt05 long open other",
    )?;
    assert_views(ctx, symbol, contract_id, user, &main_oracle)?;
    // Pinned gap: orders placed with default leverage (requested_leverage=0)
    // quote/hold stress IM at the cap, while the risk re-mark clamps the
    // stored 0 to 1x, so /options/v1/margin reports a larger initial_margin.
    ensure(
        ctx.manifest
            .known_gaps
            .iter()
            .any(|gap| gap.id == "options-default-leverage-risk-remark-uses-1x"),
        "manifest missing default-leverage risk remark gap",
    )?;
    let margin_other = margin(&mut ctx.client, symbol, other)?;
    let other_im_view = value_decimal(&margin_other, "initial_margin")?;
    ensure(
        other_im_view > other_oracle.position.margin
            && value_decimal(&margin_other, "maintenance_margin")?
                == fixed_raw_mul(
                    value_decimal(&other_row["order"], "mm_per_contract")?,
                    Decimal::ONE,
                )?
            && value_decimal(&margin_other, "cash")? == other_oracle.available,
        format!(
            "opt05 short margin read-back mismatch: {margin_other} position_margin={}",
            other_oracle.position.margin
        ),
    )?;
    let _ = main_row;

    let (p2, _main_row, other_row) = fill_pair(
        ctx,
        symbol,
        user,
        other,
        "Buy",
        "Sell",
        false,
        false,
        Decimal::ONE,
        order_timeout,
        poll_interval,
        "long-add",
    )?;
    let prem2 = fixed_raw_mul(fixed_raw_mul(p2, multiplier)?, Decimal::ONE)?;
    let fee_other2 = fixed_raw_mul(prem2, taker_rate)?;
    let im_other2 = value_decimal(&other_row["order"], "im_per_contract")?;
    let _ = im_other2;
    main_oracle = option_apply_fill(
        main_oracle,
        Decimal::ONE,
        p2,
        multiplier,
        Decimal::ZERO,
        Decimal::ZERO,
    )?;
    other_oracle = option_apply_fill(
        other_oracle,
        Decimal::from(-1),
        p2,
        multiplier,
        fee_other2,
        im_other2,
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &main_oracle,
        order_timeout,
        poll_interval,
        "opt05 long add user",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        other,
        contract_id,
        &other_oracle,
        order_timeout,
        poll_interval,
        "opt05 long add other",
    )?;
    ensure(
        main_oracle.position.size == Decimal::from(2)
            && main_oracle.position.entry_price
                == crate::oracle::fixed_raw_div(
                    fixed_raw_mul(p1, Decimal::ONE)? + fixed_raw_mul(p2, Decimal::ONE)?,
                    Decimal::from(2),
                )?,
        format!("opt05 long add average mismatch: {:?}", main_oracle.position),
    )?;
    assert_views(ctx, symbol, contract_id, user, &main_oracle)?;

    let (p3, _main_row, other_row) = fill_pair_with_avoid(
        ctx,
        symbol,
        user,
        other,
        "Sell",
        "Buy",
        true,
        true,
        Decimal::ONE,
        order_timeout,
        poll_interval,
        "long-reduce",
        Some(main_oracle.position.entry_price),
    )?;
    let prem3 = fixed_raw_mul(fixed_raw_mul(p3, multiplier)?, Decimal::ONE)?;
    let fee_other3 = fixed_raw_mul(prem3, taker_rate)?;
    let _ = value_decimal(&other_row["order"], "im_per_contract")?;
    main_oracle = option_apply_fill(
        main_oracle,
        Decimal::from(-1),
        p3,
        multiplier,
        Decimal::ZERO,
        Decimal::ZERO,
    )?;
    other_oracle = option_apply_fill(
        other_oracle,
        Decimal::ONE,
        p3,
        multiplier,
        fee_other3,
        Decimal::ZERO,
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &main_oracle,
        order_timeout,
        poll_interval,
        "opt05 long reduce user",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        other,
        contract_id,
        &other_oracle,
        order_timeout,
        poll_interval,
        "opt05 long reduce other",
    )?;
    ensure(
        main_oracle.position.size == Decimal::ONE
            && !main_oracle.position.realized_pnl.is_zero(),
        format!("opt05 long partial reduce position mismatch: {:?}", main_oracle.position),
    )?;
    assert_views(ctx, symbol, contract_id, user, &main_oracle)?;

    let (_p4, _main_row, _other_row) = fill_pair(
        ctx,
        symbol,
        user,
        other,
        "Sell",
        "Buy",
        true,
        true,
        Decimal::ONE,
        order_timeout,
        poll_interval,
        "long-close",
    )?;
    let prem4 = fixed_raw_mul(fixed_raw_mul(_p4, multiplier)?, Decimal::ONE)?;
    let fee_other4 = fixed_raw_mul(prem4, taker_rate)?;
    main_oracle = normalize(option_apply_fill(
        main_oracle,
        Decimal::from(-1),
        _p4,
        multiplier,
        Decimal::ZERO,
        Decimal::ZERO,
    )?);
    other_oracle = normalize(option_apply_fill(
        other_oracle,
        Decimal::ONE,
        _p4,
        multiplier,
        fee_other4,
        Decimal::ZERO,
    )?);
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &main_oracle,
        order_timeout,
        poll_interval,
        "opt05 long close user flat",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        other,
        contract_id,
        &other_oracle,
        order_timeout,
        poll_interval,
        "opt05 long close other flat",
    )?;
    assert_views(ctx, symbol, contract_id, user, &main_oracle)?;

    // ------------------------------------------------------------ short lifecycle
    let (s1, main_row, _other_row) = fill_pair(
        ctx,
        symbol,
        user,
        other,
        "Sell",
        "Buy",
        false,
        false,
        Decimal::ONE,
        order_timeout,
        poll_interval,
        "short-open",
    )?;
    let sp1 = fixed_raw_mul(fixed_raw_mul(s1, multiplier)?, Decimal::ONE)?;
    let sfee1 = fixed_raw_mul(sp1, taker_rate)?;
    let sim_main = value_decimal(&main_row["order"], "im_per_contract")?;
    main_oracle = option_apply_fill(
        main_oracle,
        Decimal::from(-1),
        s1,
        multiplier,
        Decimal::ZERO,
        sim_main,
    )?;
    other_oracle = option_apply_fill(
        other_oracle,
        Decimal::ONE,
        s1,
        multiplier,
        sfee1,
        Decimal::ZERO,
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &main_oracle,
        order_timeout,
        poll_interval,
        "opt05 short open user",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        other,
        contract_id,
        &other_oracle,
        order_timeout,
        poll_interval,
        "opt05 short open other",
    )?;
    assert_views(ctx, symbol, contract_id, user, &main_oracle)?;
    let margin_main = margin(&mut ctx.client, symbol, user)?;
    ensure(
        value_decimal(&margin_main, "initial_margin")? > main_oracle.position.margin
            && value_decimal(&margin_main, "maintenance_margin")?
                == fixed_raw_mul(
                    value_decimal(&main_row["order"], "mm_per_contract")?,
                    Decimal::ONE,
                )?
            && value_decimal(&margin_main, "cash")? == main_oracle.available,
        format!("opt05 short main margin mismatch: {margin_main}"),
    )?;

    let (s2, main_row, _other_row) = fill_pair(
        ctx,
        symbol,
        user,
        other,
        "Sell",
        "Buy",
        false,
        false,
        Decimal::ONE,
        order_timeout,
        poll_interval,
        "short-add",
    )?;
    let sp2 = fixed_raw_mul(fixed_raw_mul(s2, multiplier)?, Decimal::ONE)?;
    let sfee2 = fixed_raw_mul(sp2, taker_rate)?;
    let sim_main2 = value_decimal(&main_row["order"], "im_per_contract")?;
    main_oracle = option_apply_fill(
        main_oracle,
        Decimal::from(-1),
        s2,
        multiplier,
        Decimal::ZERO,
        sim_main2,
    )?;
    other_oracle = option_apply_fill(
        other_oracle,
        Decimal::ONE,
        s2,
        multiplier,
        sfee2,
        Decimal::ZERO,
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &main_oracle,
        order_timeout,
        poll_interval,
        "opt05 short add user",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        other,
        contract_id,
        &other_oracle,
        order_timeout,
        poll_interval,
        "opt05 short add other",
    )?;
    ensure(
        main_oracle.position.size == Decimal::from(-2)
            && main_oracle.position.margin == sim_main + sim_main2
            && other_oracle.position.size == Decimal::from(2),
        format!("opt05 short add position mismatch: main={:?} other={:?}", main_oracle.position, other_oracle.position),
    )?;
    assert_views(ctx, symbol, contract_id, user, &main_oracle)?;

    let (s3, main_row, other_row) = fill_pair_with_avoid(
        ctx,
        symbol,
        user,
        other,
        "Buy",
        "Sell",
        true,
        true,
        Decimal::ONE,
        order_timeout,
        poll_interval,
        "short-reduce",
        Some(main_oracle.position.entry_price),
    )?;
    let sp3 = fixed_raw_mul(fixed_raw_mul(s3, multiplier)?, Decimal::ONE)?;
    let sfee3 = fixed_raw_mul(sp3, taker_rate)?;
    let _ = main_row;
    let _ = other_row;
    main_oracle = option_apply_fill(
        main_oracle,
        Decimal::ONE,
        s3,
        multiplier,
        Decimal::ZERO,
        Decimal::ZERO,
    )?;
    other_oracle = option_apply_fill(
        other_oracle,
        Decimal::from(-1),
        s3,
        multiplier,
        sfee3,
        Decimal::ZERO,
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &main_oracle,
        order_timeout,
        poll_interval,
        "opt05 short reduce user",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        other,
        contract_id,
        &other_oracle,
        order_timeout,
        poll_interval,
        "opt05 short reduce other",
    )?;
    ensure(
        main_oracle.position.size == Decimal::from(-1)
            && !main_oracle.position.realized_pnl.is_zero()
            && main_oracle.position.margin < sim_main + sim_main2,
        format!("opt05 short partial reduce mismatch: {:?}", main_oracle.position),
    )?;
    assert_views(ctx, symbol, contract_id, user, &main_oracle)?;

    let (s4, main_row, other_row) = fill_pair(
        ctx,
        symbol,
        user,
        other,
        "Buy",
        "Sell",
        true,
        true,
        Decimal::ONE,
        order_timeout,
        poll_interval,
        "short-close",
    )?;
    let sp4 = fixed_raw_mul(fixed_raw_mul(s4, multiplier)?, Decimal::ONE)?;
    let sfee4 = fixed_raw_mul(sp4, taker_rate)?;
    let _ = main_row;
    let _ = other_row;
    main_oracle = normalize(option_apply_fill(
        main_oracle,
        Decimal::ONE,
        s4,
        multiplier,
        Decimal::ZERO,
        Decimal::ZERO,
    )?);
    other_oracle = normalize(option_apply_fill(
        other_oracle,
        Decimal::from(-1),
        s4,
        multiplier,
        sfee4,
        Decimal::ZERO,
    )?);
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &main_oracle,
        order_timeout,
        poll_interval,
        "opt05 short close user flat",
    )?;
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        other,
        contract_id,
        &other_oracle,
        order_timeout,
        poll_interval,
        "opt05 short close other flat",
    )?;
    assert_views(ctx, symbol, contract_id, user, &main_oracle)?;

    // ------------------------------------------------------------ underlying-wide aggregation
    let base_under = account_oracle(&mut ctx.client, symbol, user, contract_id)?;
    let pre_under_available = base_under.available;
    let (pm, _main_row, _other_row) = fill_pair(
        ctx,
        symbol,
        user,
        other,
        "Buy",
        "Sell",
        false,
        false,
        Decimal::ONE,
        order_timeout,
        poll_interval,
        "under-call",
    )?;
    let premium_call =
        fixed_raw_mul(fixed_raw_mul(pm, multiplier)?, Decimal::ONE)?;
    let (pp, _main_row, _other_row) = fill_pair(
        ctx,
        put_symbol,
        user,
        other,
        "Buy",
        "Sell",
        false,
        false,
        Decimal::ONE,
        order_timeout,
        poll_interval,
        "under-put",
    )?;
    let premium_put =
        fixed_raw_mul(fixed_raw_mul(pp, multiplier)?, Decimal::ONE)?;
    let expected_under_available = pre_under_available - premium_call - premium_put;
    let under_positions = positions_underlying(&mut ctx.client, &profile.underlying_code, user)?;
    ensure(
        under_positions.len() == 2
            && under_positions.iter().any(|row| {
                row.get("position")
                    .and_then(|position| position.get("contract"))
                    .and_then(Value::as_u64)
                    == Some(contract_id)
            })
            && under_positions.iter().any(|row| {
                row.get("position")
                    .and_then(|position| position.get("contract"))
                    .and_then(Value::as_u64)
                    == Some(put_contract_id)
            }),
        format!("opt05 underlying positions aggregation mismatch: {under_positions:?}"),
    )?;
    ensure(
        positions(&mut ctx.client, symbol, user)?.len() == 1
            && positions(&mut ctx.client, put_symbol, user)?.len() == 1,
        "opt05 symbol-filtered positions mismatch",
    )?;
    let under_account = account_underlying(&mut ctx.client, &profile.underlying_code, user)?;
    let (ua_available, ua_held) = account_numbers(&under_account)?;
    ensure(
        ua_available == expected_under_available
            && ua_held.is_zero()
            && under_account
                .get("positions")
                .and_then(Value::as_array)
                .is_some_and(|rows| rows.len() == 2),
        format!("opt05 underlying account aggregation mismatch: {under_account} expected={expected_under_available}"),
    )?;
    // Pinned projection nuance: all QQQ contracts share one options ledger
    // cell, so /overview is ledger-wide even when ?symbol= is supplied; only
    // /positions?symbol= and /state?symbol= are contract-scoped.
    ensure(
        ctx.manifest
            .known_gaps
            .iter()
            .any(|gap| gap.id == "options-overview-symbol-does-not-filter-shared-ledger"),
        "manifest missing overview shared-ledger scoping gap",
    )?;
    let call_overview = overview(&mut ctx.client, symbol, user)?;
    ensure(
        call_overview
            .get("overview")
            .and_then(|ov| ov.get("positions"))
            .and_then(Value::as_array)
            .is_some_and(|rows| rows.len() == 2),
        "opt05 overview should expose ledger-wide positions for shared cell",
    )?;
    let put_overview = overview(&mut ctx.client, put_symbol, user)?;
    ensure(
        put_overview
            .get("overview")
            .and_then(|ov| ov.get("positions"))
            .and_then(Value::as_array)
            .is_some_and(|rows| rows.len() == 2),
        "opt05 put overview should also be ledger-wide",
    )?;
    let call_state = state(&mut ctx.client, symbol, user)?;
    ensure(
        call_state
            .get("state")
            .and_then(|st| st.get("positions"))
            .and_then(Value::as_array)
            .is_some_and(|rows| rows.len() == 1),
        "opt05 call state should contain only the selected contract",
    )?;
    let put_state = state(&mut ctx.client, put_symbol, user)?;
    ensure(
        put_state
            .get("state")
            .and_then(|st| st.get("positions"))
            .and_then(Value::as_array)
            .is_some_and(|rows| rows.len() == 1),
        "opt05 put state should contain only the selected contract",
    )?;

    // Close the two long positions; account cash matches premium round trip.
    let (pm_close, _main_row, _other_row) = fill_pair(
        ctx,
        symbol,
        user,
        other,
        "Sell",
        "Buy",
        true,
        true,
        Decimal::ONE,
        order_timeout,
        poll_interval,
        "under-call-close",
    )?;
    let close_call_premium =
        fixed_raw_mul(fixed_raw_mul(pm_close, multiplier)?, Decimal::ONE)?;
    let (pp_close, _main_row, _other_row) = fill_pair(
        ctx,
        put_symbol,
        user,
        other,
        "Sell",
        "Buy",
        true,
        true,
        Decimal::ONE,
        order_timeout,
        poll_interval,
        "under-put-close",
    )?;
    let close_put_premium =
        fixed_raw_mul(fixed_raw_mul(pp_close, multiplier)?, Decimal::ONE)?;
    let expected_final_available =
        expected_under_available + close_call_premium + close_put_premium;
    let expected_flat = OptionAccountOracle {
        available: expected_final_available,
        held: Decimal::ZERO,
        position: OptionPositionOracle::default(),
    };
    wait_account_oracle(
        &mut ctx.client,
        symbol,
        user,
        contract_id,
        &expected_flat,
        order_timeout,
        poll_interval,
        "opt05 underlying phase flat user",
    )?;
    ensure(
        positions_underlying(&mut ctx.client, &profile.underlying_code, user)?.is_empty()
            && positions_underlying(&mut ctx.client, &profile.underlying_code, other)?.is_empty(),
        "opt05 underlying positions not flat after close",
    )?;
    let _ = account(&mut ctx.client, symbol, user)?;
    let _ = require_json_object;
    let _ = withdraw_all_collateral(ctx, user, symbol, order_timeout, poll_interval)?;
    let _ = withdraw_all_collateral(ctx, other, symbol, order_timeout, poll_interval)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_helper_and_position_row_match() {
        let state = OptionAccountOracle {
            available: Decimal::from(5),
            held: Decimal::ZERO,
            position: OptionPositionOracle {
                size: Decimal::ZERO,
                entry_price: Decimal::ZERO,
                margin: Decimal::ZERO,
                realized_pnl: Decimal::from(3),
            },
        };
        assert_eq!(normalize(state).position, OptionPositionOracle::default());
        let row = serde_json::json!({
            "position": {
                "size": "1", "entry_price": "38.65", "margin": "0", "realized_pnl": "0"
            }
        });
        assert!(row_matches_position(&row, &OptionPositionOracle {
            size: Decimal::ONE,
            entry_price: Decimal::from_str_exact("38.65").unwrap(),
            margin: Decimal::ZERO,
            realized_pnl: Decimal::ZERO,
        }).unwrap());
        assert!(row_matches_position(&serde_json::json!({}), &OptionPositionOracle::default()).is_err());
    }
}
