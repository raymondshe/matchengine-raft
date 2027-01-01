use super::*;
use futures_util::TryStreamExt;

pub(crate) async fn inspect(c: &mut SqliteConnection) -> Result<(i64, i64)> {
    let schema:i64=sqlx::query_scalar("SELECT count(*) FROM sqlite_schema WHERE name IN ('order_balance_sizes','balance_size_no_update','balance_size_no_delete','balance_size_no_replace','balance_size_receipts')").fetch_one(&mut *c).await?;
    if schema == 0 {
        let missing = sqlx::query_scalar(
            "SELECT count(*) FROM commands WHERE json_type(result,'$.balanceSizing')='object'",
        )
        .fetch_one(c)
        .await?;
        return Ok((0, missing));
    }
    if schema != 5 {
        return Ok((0, 1));
    }
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM order_balance_sizes")
        .fetch_one(&mut *c)
        .await?;
    let receipts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM commands WHERE json_type(result,'$.balanceSizing')='object'",
    )
    .fetch_one(&mut *c)
    .await?;
    let mut errors = (count - receipts).abs();
    let mut rows = sqlx::query(include_str!("receipts.sql")).fetch(c);
    while let Some(row) = rows.try_next().await? {
        if !valid(&row) {
            errors += 1;
        }
    }
    Ok((count, errors))
}
fn valid(r: &SqliteRow) -> bool {
    let val = |key| r.get::<i64, _>(key);
    let field = |key| r.get::<Option<&str>, _>(key);
    let (Some(owner), Some(symbol), Some(venue), Some(side), Some(wallet), Some(stored)) = (
        field("uid"),
        field("symbol"),
        field("venue"),
        field("side"),
        field("wallet"),
        field("result"),
    ) else {
        return false;
    };
    let Ok(out) = serde_json::from_str::<Value>(stored) else {
        return false;
    };
    let (price, qty, used, borrowed) =
        (val("price"), val("quantity"), val("used"), val("borrowed"));
    let close = field("intent") == Some("close");
    let asset = if close || (venue == "spot" && side == "sell") {
        symbol
    } else {
        "USDT"
    };
    let free = val("available");
    let actual_budget =
        (i128::from(free) + i128::from(val("borrowable"))) * i128::from(val("percent")) / 100;
    if price <= 0
        || qty <= 0
        || ![1, 2, 3, 5, 10].contains(&val("lev"))
        || !(1..=100).contains(&val("percent"))
        || Some(owner) != field("signer")
        || out["balanceSizing"] != receipt(r)
        || field("asset") != Some(asset)
        || price != val("initial_price")
        || qty != val("initial_size")
        || used > val("authorized")
        || i128::from(used) > actual_budget
        || borrowed != (used - free).max(0)
        || borrowed > val("borrowable")
    {
        return false;
    }
    if close {
        return venue == "perp" && used == qty && r.get::<Option<i64>, _>("hold_move").is_none();
    }
    let revision = val("fee_revision");
    let rates = if revision == 0 {
        commissions::Rates::default()
    } else {
        if field("fee_symbol") != Some(symbol) || field("fee_venue") != Some(venue) {
            return false;
        }
        commissions::Rates {
            revision,
            maker: val("maker_ppm"),
            taker: val("taker_ppm"),
        }
    };
    let cash = if let Some(target) = out["quoteOrder"]["requested"].as_str() {
        fixed(target)
    } else {
        notional(qty, price)
    };
    let reserve = Reserve {
        venue,
        side,
        symbol,
        leverage: val("lev"),
        price,
        fees: rates,
    };
    cash.and_then(|value| reserve.amount(qty, value))
        .is_ok_and(|n| n == used)
        && field("move_owner") == Some(owner)
        && field("move_wallet") == Some(wallet)
        && field("move_asset") == Some(asset)
        && field("move_ref") == field("order_id")
        && r.get::<Option<i64>, _>("free_delta") == Some(-used)
        && r.get::<Option<i64>, _>("held_delta") == Some(used)
        && r.get::<Option<i64>, _>("free_after").is_some_and(|after| {
            i128::from(after) + i128::from(used) - i128::from(borrowed) == i128::from(free)
        })
}
