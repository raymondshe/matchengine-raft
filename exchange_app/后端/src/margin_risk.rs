use crate::{
    core::*,
    margin::{self, Cause, Market},
    trade::{self, Placement},
};
use serde_json::json;
use sqlx::{Connection, SqliteConnection};

const TICK: i64 = 1_000_000;

async fn settle_cash(
    c: &mut SqliteConnection,
    uid: &str,
    market: Market,
    order: Option<&str>,
) -> Result<()> {
    for coin in market.coins() {
        let free = balance(c, uid, market.wallet, coin).await?.0;
        margin::repay(
            c,
            uid,
            market,
            coin,
            free,
            Cause {
                source: "liquidation",
                order,
            },
            false,
        )
        .await?;
    }
    Ok(())
}
async fn liquidate(
    app: &App,
    c: &mut SqliteConnection,
    uid: &str,
    market: Market,
    mark: i64,
) -> Result<()> {
    if !margin::at_risk(c, uid, market, mark).await? {
        return Ok(());
    }
    trade::clear_user(c, uid, Some(market.wallet)).await?;
    settle_cash(c, uid, market, None).await?;
    // Releasing a funded order and paying from cash can restore collateral coverage.
    // Recheck before selling or buying assets on the customer's behalf.
    if !margin::at_risk(c, uid, market, mark).await? {
        return Ok(());
    }
    let step = trade::quantity_step("spot", market.symbol);
    let owed_base = margin::owed(c, uid, market, market.symbol).await?;
    let (side, qty, price) = if owed_base > 0 {
        let cash = balance(c, uid, market.wallet, "USDT").await?.0;
        let lot_cap = i128::from(cash) * i128::from(SCALE) / i128::from(step);
        let price = i128::from((mark + mark / 10).min(MAX_FIXED)).min(lot_cap) as i64 / TICK * TICK;
        if price == 0 {
            return Ok(());
        }
        let affordable = i128::from(cash) * i128::from(SCALE) / i128::from(price);
        let remaining = i128::from(owed_base);
        let target = ((remaining + i128::from(step) - 1) / i128::from(step)) * i128::from(step);
        (
            "buy",
            target.min(affordable).min(i128::from(MAX_FIXED)) as i64 / step * step,
            price,
        )
    } else {
        let owed = margin::owed(c, uid, market, "USDT").await?;
        if owed == 0 {
            return Ok(());
        }
        let price = (mark - mark / 10 + TICK - 1) / TICK * TICK;
        let available = balance(c, uid, market.wallet, market.symbol).await?.0;
        let maximum = i128::from(i64::MAX) * i128::from(SCALE) / i128::from(price);
        let lot_value = i128::from(price) * i128::from(step);
        let needed =
            (i128::from(owed) * i128::from(SCALE) + lot_value - 1) / lot_value * i128::from(step);
        (
            "sell",
            i128::from(available.min(MAX_FIXED))
                .min(maximum)
                .min(needed) as i64
                / step
                * step,
            price,
        )
    };
    if qty == 0 || price <= 0 || price > MAX_FIXED {
        return Ok(());
    }
    let user = User {
        id: uid.to_owned(),
        role: "customer".into(),
        frozen: false,
        banned: false,
        merchant: String::new(),
    };
    let order = json!({"symbol":market.symbol,"venue":"spot","wallet":"margin","side":side,"type":"market","quantity":fmt(qty),"price":fmt(price)});
    let mut sale = c.begin().await?;
    match trade::submit(app, &mut sale, &user, &order, Placement::Liquidation).await {
        Ok(result) => {
            settle_cash(&mut sale, uid, market, result["id"].as_str()).await?;
            sale.commit().await?;
        }
        Err(e) if e.0 == axum::http::StatusCode::UNPROCESSABLE_ENTITY => {
            sale.rollback().await?;
        }
        Err(e) => return Err(e),
    }
    Ok(())
}
pub async fn scan(app: &App) -> Result<()> {
    let mut markets = margin::MARKETS.map(|m| (m, Some(String::new())));
    while markets.iter().any(|(_, cursor)| cursor.is_some()) {
        for (market, cursor) in &mut markets {
            let Some(after) = cursor.take() else { continue };
            let mut read = app.db.begin().await?;
            let Some((mark, _)) = trade::references::spot(&mut read, market.symbol)
                .await?
                .filter(|(p, t)| *p > 0 && trade::fresh_mark(*t))
            else {
                continue;
            };
            let (risk, next) = margin::candidates(&mut read, *market, &after, mark).await?;
            read.commit().await?;
            *cursor = next;
            for uid in risk {
                let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
                let Some((current, observed)) = trade::references::spot(&mut tx, market.symbol)
                    .await?
                    .filter(|(p, t)| *p > 0 && trade::fresh_mark(*t))
                else {
                    *cursor = None;
                    break;
                };
                let outcome = async {
                    let watched =
                        margin::calls::observe(&mut tx, &uid, *market, current, observed).await?;
                    margin::topup::apply(&mut tx, &uid, *market, current, observed).await?;
                    liquidate(app, &mut tx, &uid, *market, current).await?;
                    if watched {
                        margin::calls::after_settlement(&mut tx, &uid, *market, current).await?;
                    }
                    Ok::<(), Error>(())
                }
                .await;
                match outcome {
                    Ok(()) => tx.commit().await?,
                    Err(e) => {
                        tx.rollback().await?;
                        eprintln!("margin liquidation {}: {}", market.symbol, e.1);
                    }
                }
            }
        }
    }
    Ok(())
}
pub async fn worker(app: App) {
    let mut t = tokio::time::interval(std::time::Duration::from_secs(8));
    t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        t.tick().await;
        if let Err(e) = scan(&app).await {
            eprintln!("margin risk: {}", e.1);
        }
    }
}
