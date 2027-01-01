use super::*;
use std::time::Duration;

pub const PAYMENT: &str = "BNB抵扣成交手续费";
pub const RECEIPT: &str = "平台BNB成交手续费";
pub const REFUND: &str = "逐仓返还成交手续费";
pub const RETURN: &str = "平台退回逐仓成交手续费";
pub const WINDOW: i64 = 90_000;
pub const DEADLINE: i64 = 48 * 3600 * 1000;

pub async fn install(c: &mut SqliteConnection) -> Result<()> {
    sqlx::raw_sql(include_str!("../../../bnb_fees.sql"))
        .execute(&mut *c)
        .await?;
    let has_futures: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pragma_table_info('bnb_fee_preferences') WHERE name='futures_enabled')")
        .fetch_one(&mut *c).await?;
    if !has_futures {
        sqlx::query("ALTER TABLE bnb_fee_preferences ADD COLUMN futures_enabled INTEGER CHECK(futures_enabled IN(0,1))")
            .execute(&mut *c).await?;
    }
    sqlx::raw_sql(include_str!("../../../perp_bnb_fees.sql"))
        .execute(c)
        .await?;
    Ok(())
}

pub async fn preference(c: &mut SqliteConnection, uid: &str) -> Result<Value> {
    let (revision, enabled, futures_revision, futures_enabled): (i64, bool, i64, bool) =
        sqlx::query_as("WITH latest AS (SELECT seq,enabled FROM bnb_fee_preferences WHERE uid=?1 ORDER BY seq DESC LIMIT 1),
            futures AS (SELECT seq,futures_enabled FROM bnb_fee_preferences WHERE uid=?1 AND futures_enabled IS NOT NULL ORDER BY seq DESC LIMIT 1)
            SELECT COALESCE((SELECT seq FROM latest),0), COALESCE((SELECT enabled FROM latest),0),
              COALESCE((SELECT seq FROM futures),0), COALESCE((SELECT futures_enabled FROM futures),0)")
        .bind(uid).fetch_one(c).await?;
    Ok(
        json!({"enabled":enabled,"revision":revision.to_string(),"discountPercent":25,
        "futures":{"enabled":futures_enabled,"revision":futures_revision.to_string(),"discountPercent":10}}),
    )
}

pub async fn set(c: &mut SqliteConnection, u: &User, v: &Value) -> Result<Value> {
    ensure(u.role == "customer", "请使用顾客账户")?;
    let enabled = v["enabled"]
        .as_bool()
        .ok_or_else(|| bad("请选择是否使用 BNB 抵扣"))?;
    let futures = v["kind"] == "set_perp_bnb_fee";
    let current = preference(c, &u.id).await?;
    let selected = if futures {
        &current["futures"]
    } else {
        &current
    };
    ensure(
        v["expected"] == selected["revision"],
        "BNB 抵扣设置已变化，请刷新确认",
    )?;
    if selected["enabled"] == enabled {
        return Ok(current);
    }
    // Every event includes the current spot setting for matchers and clients predating futures discounts.
    let spot_enabled = if futures {
        current["enabled"] == true
    } else {
        enabled
    };
    let version = sqlx::query(
        "INSERT INTO bnb_fee_preferences(uid,enabled,after_fill,at_ms,futures_enabled)
        VALUES(?,?,(SELECT COALESCE(MAX(seq),0) FROM fills),?,?)",
    )
    .bind(&u.id)
    .bind(spot_enabled)
    .bind(now_ms())
    .bind(futures.then_some(enabled))
    .execute(&mut *c)
    .await?
    .last_insert_rowid();
    let action = if futures {
        "set_perp_bnb_fee"
    } else {
        "set_bnb_fee"
    };
    let market = if futures { "合约 " } else { " " };
    let verb = if enabled { "开启" } else { "关闭" };
    crate::core::audit(
        c,
        &u.id,
        action,
        &version.to_string(),
        &format!("{verb}{market}BNB 手续费抵扣"),
    )
    .await?;
    preference(c, &u.id).await
}

fn payment_wallet(venue: &str) -> &'static str {
    if venue == "perp" { "futures" } else { "spot" }
}

// Compute a bounded average using integers. Each source is an accepted public spot
// sample. A match cannot set the conversion rate using its own execution price.
pub(super) async fn average(
    c: &mut SqliteConnection,
    symbol: &str,
    at: i64,
    through: i64,
) -> Result<(i64, i64)> {
    if symbol == "USDT" {
        return Ok((SCALE, 0));
    }
    let prices: Vec<(i64,i64)> = sqlx::query_as("SELECT price,observed_ms FROM spot_reference_history WHERE symbol=? AND observed_ms BETWEEN ? AND ? ORDER BY observed_ms DESC LIMIT 12")
        .bind(symbol).bind(at-WINDOW).bind(through.min(at)).fetch_all(c).await?;
    Ok(if prices.is_empty() {
        (0, 0)
    } else {
        (
            (prices.iter().map(|p| i128::from(p.0)).sum::<i128>() / prices.len() as i128) as i64,
            prices[0].1,
        )
    })
}

pub(super) fn converted(normal: i64, asset_rate: i64, bnb_rate: i64, venue: &str) -> Option<i64> {
    if normal <= 0 || !(1..=MAX_FIXED).contains(&asset_rate) || !(1..=MAX_FIXED).contains(&bnb_rate)
    {
        return None;
    }
    let value = i128::from(normal) * i128::from(asset_rate);
    let (numerator, denominator) = if venue == "perp" { (9, 10) } else { (3, 4) };
    let divisor = denominator * i128::from(bnb_rate);
    let atoms = (numerator * value + divisor / 2) / divisor;
    // When rounding a very small fee would give a free fill or cost more than
    // charging its original currency, keep the original fee.
    if atoms == 0 || atoms * i128::from(bnb_rate) > value {
        return None;
    }
    i64::try_from(atoms).ok()
}

#[derive(Clone, Copy)]
struct Cash {
    free: i64,
    movement: Option<i64>,
}
async fn cash(c: &mut SqliteConnection, uid: &str, wallet: &str) -> Result<Cash> {
    let (free,movement) = sqlx::query_as("SELECT COALESCE((SELECT free FROM wallets WHERE uid=?1 AND wallet=?2 AND asset='BNB'),0),
        (SELECT seq FROM movements WHERE uid=?1 AND wallet=?2 AND asset='BNB' ORDER BY seq DESC LIMIT 1)")
        .bind(uid).bind(wallet).fetch_one(c).await?;
    Ok(Cash { free, movement })
}
pub(in crate::trade) struct Attempt {
    preference: i64,
    normal: i64,
    pub(in crate::trade) amount: i64,
    asset_rate: i64,
    bnb_rate: i64,
    asset_through: i64,
    bnb_through: i64,
    at: i64,
    state: &'static str,
    reason: &'static str,
    opening: Option<Cash>,
    pub(in crate::trade) payment: Option<i64>,
}
pub(in crate::trade) async fn assess(
    c: &mut SqliteConnection,
    o: &Order,
    asset: &str,
    normal: i64,
    version: i64,
    at: i64,
) -> Result<Attempt> {
    let ((asset_rate, asset_through), (bnb_rate, bnb_through)) = if asset == "BNB" {
        ((SCALE, 0), (SCALE, 0))
    } else {
        (
            average(c, asset, at, at).await?,
            average(c, "BNB", at, at).await?,
        )
    };
    let amount = converted(normal, asset_rate, bnb_rate, &o.venue).unwrap_or(0);
    let mut result = Attempt {
        preference: version,
        normal,
        amount,
        asset_rate,
        bnb_rate,
        asset_through,
        bnb_through,
        at,
        state: "standard",
        reason: "",
        opening: None,
        payment: None,
    };
    result.reason = if asset_rate == 0 || bnb_rate == 0 {
        "price"
    } else if amount == 0 {
        "precision"
    } else if crate::native_deposits::network_held(c, "BSC").await? {
        "chain"
    } else {
        let available = cash(c, &o.user, payment_wallet(&o.venue)).await?;
        result.opening = Some(available);
        if available.free < amount {
            "balance"
        } else if balance(c, POOL, TREASURY, "BNB").await?.0 > i64::MAX - amount {
            "capacity"
        } else {
            result.state = if o.wallet == payment_wallet(&o.venue) {
                "applied"
            } else {
                "pending"
            };
            ""
        }
    };
    Ok(result)
}
pub(in crate::trade) async fn pay(
    c: &mut SqliteConnection,
    uid: &str,
    wallet: &str,
    amount: i64,
    journal: &str,
) -> Result<Option<i64>> {
    let movement = change_recorded(c, uid, wallet, "BNB", (-amount, 0), journal, PAYMENT).await?;
    change(c, POOL, TREASURY, "BNB", (amount, 0), journal, RECEIPT).await?;
    Ok(movement)
}
async fn accumulate(c: &mut SqliteConnection, order: &str, offset: i64, amount: i64) -> Result<()> {
    let row =
        sqlx::query("SELECT native_offset,bnb_paid FROM bnb_fee_order_totals WHERE order_id=?")
            .bind(order)
            .fetch_optional(&mut *c)
            .await?;
    let (mut original, mut bnb) = (0i128, 0i128);
    if let Some(r) = row {
        original = super::wide(&r, "native_offset")?;
        bnb = super::wide(&r, "bnb_paid")?;
    }
    sqlx::query("INSERT INTO bnb_fee_order_totals(order_id,native_offset,bnb_paid) VALUES(?,?,?)
        ON CONFLICT(order_id) DO UPDATE SET native_offset=excluded.native_offset,bnb_paid=excluded.bnb_paid")
        .bind(order).bind((original+i128::from(offset)).to_string()).bind((bnb+i128::from(amount)).to_string()).execute(c).await?;
    Ok(())
}
impl Attempt {
    pub(in crate::trade) fn immediate(&self) -> bool {
        self.state == "applied"
    }
    pub(in crate::trade) async fn record(
        &self,
        c: &mut SqliteConnection,
        o: &Order,
        fill: i64,
        native_paid: i64,
    ) -> Result<()> {
        sqlx::query("INSERT INTO bnb_fee_fills(fill_seq,order_id,uid,preference,normal,bnb,asset_rate,bnb_rate,asset_through,bnb_through,at_ms,state,reason,settled_ms,opening_cash,opening_witness,payment_move)
            VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")
            .bind(fill).bind(&o.id).bind(&o.user).bind(self.preference).bind(self.normal).bind(self.amount)
            .bind(self.asset_rate).bind(self.bnb_rate).bind(self.asset_through).bind(self.bnb_through).bind(self.at).bind(self.state).bind(self.reason)
            .bind((self.state!="pending").then_some(self.at)).bind(self.opening.map(|a|a.free))
            .bind(self.opening.and_then(|a|a.movement)).bind(self.payment).execute(&mut *c).await?;
        if self.immediate() {
            accumulate(c, &o.id, native_paid, self.amount).await?;
        }
        Ok(())
    }
}

async fn settle(c: &mut SqliteConnection, r: &SqliteRow) -> Result<()> {
    let uid: &str = r.get("uid");
    let order: &str = r.get("order_id");
    let wallet: &str = r.get("wallet");
    let asset = asset_for("spot", r.get("side"), r.get("symbol"));
    let amount: i64 = r.get("bnb");
    let normal: i64 = r.get("normal");
    let at = now_ms().max(r.get("at_ms"));
    let available = cash(c, uid, "spot").await?;
    let asset_held = if let Some(network) = crate::native_nodes::network_for(asset) {
        crate::native_deposits::network_held(c, network).await?
    } else {
        false
    };
    let reason = if at - r.get::<i64, _>("at_ms") >= DEADLINE {
        "expired"
    } else if r.get::<bool, _>("frozen") || r.get::<bool, _>("banned") {
        "restricted"
    } else if asset_held || crate::native_deposits::network_held(c, "BSC").await? {
        "chain"
    } else if available.free < amount {
        "balance"
    } else if balance(c, uid, wallet, asset).await?.0 > i64::MAX - normal
        || balance(c, POOL, TREASURY, "BNB").await?.0 > i64::MAX - amount
    {
        "capacity"
    } else {
        ""
    };
    let (payment, refund) = if reason.is_empty() {
        let journal = format!("{}/bnb", r.get::<&str, _>("journal"));
        let payment = pay(c, uid, "spot", amount, &journal).await?;
        change(c, POOL, TREASURY, asset, (-normal, 0), &journal, RETURN).await?;
        let refund = change_recorded(c, uid, wallet, asset, (normal, 0), &journal, REFUND).await?;
        accumulate(c, order, normal, amount).await?;
        (payment, refund)
    } else {
        (None, None)
    };
    vip::finish(c, r.get("fill_seq"), order, Some((reason.is_empty(), at))).await?;
    let done=sqlx::query("UPDATE bnb_fee_fills SET state=?,reason=?,settled_ms=?,payment_move=?,refund_move=?,closing_cash=?,closing_witness=? WHERE seq=? AND state='pending'")
        .bind(if reason.is_empty() {"applied"} else {"standard"}).bind(reason).bind(at).bind(payment).bind(refund)
        .bind(available.free).bind(available.movement).bind(r.get::<i64,_>("seq")).execute(&mut *c).await?;
    ensure(done.rows_affected() == 1, "逐仓手续费结算状态已变化")?;
    crate::invite::settle(c, r.get("fill_seq"), order).await
}
async fn batch(app: &App) -> Result<bool> {
    let pending: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM bnb_fee_fills WHERE state='pending')")
            .fetch_one(&app.db)
            .await?;
    if !pending {
        return Ok(false);
    }
    let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
    let rows=sqlx::query("SELECT b.*,o.wallet,o.side,o.symbol,u.frozen,u.banned,x.journal FROM bnb_fee_fills b JOIN orders o ON o.id=b.order_id AND o.uid=b.uid
        JOIN users u ON u.id=b.uid JOIN trade_fill_fees x ON x.fill_seq=b.fill_seq AND x.order_id=b.order_id WHERE b.state='pending' ORDER BY b.seq LIMIT 16")
        .fetch_all(&mut *tx).await?;
    for r in &rows {
        settle(&mut tx, r).await?;
    }
    tx.commit().await?;
    Ok(rows.len() == 16)
}
pub async fn worker(app: App) {
    loop {
        let delay = match batch(&app).await {
            Ok(true) => 10,
            Ok(false) => 1000,
            Err(e) => {
                eprintln!("逐仓 BNB 手续费结算: {}", e.1);
                2000
            }
        };
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
}

pub(crate) fn proof(r: &SqliteRow, asset: &str, venue: &str) -> Option<Value> {
    let state = r.get::<Option<&str>, _>("bnb_state")?;
    let mut info = json!({"state":state,"reason":r.get::<&str,_>("bnb_reason"),"standardAsset":asset,"standard":fmt(r.get("bnb_normal")),
        "quotedBnb":fmt(r.get("bnb_amount")),"discountPercent":if venue=="perp"{10}else{25},"wallet":payment_wallet(venue),
        "rateBasis":if asset=="BNB" {"identity"} else {"USDT"},"assetRate":fmt(r.get("bnb_asset_rate")),"bnbRate":fmt(r.get("bnb_rate")),
        "assetObservedMs":r.get::<i64,_>("bnb_asset_through"),"bnbObservedMs":r.get::<i64,_>("bnb_through"),
        "atMs":r.get::<i64,_>("bnb_at"),"settledMs":r.get::<Option<i64>,_>("bnb_settled"),
        "preference":r.get::<i64,_>("bnb_preference").to_string(),
        "paymentMovement":r.get::<Option<i64>,_>("bnb_payment").map(|n|n.to_string()),
        "refundMovement":r.get::<Option<i64>,_>("bnb_refund").map(|n|n.to_string())});
    if venue == "perp" {
        info["usdtPaid"] = json!(fmt(r.get("paid")));
        info["usdtWaived"] = json!(fmt(r.get("waived")));
    }
    Some(info)
}
pub(crate) fn attach(r: &SqliteRow, fee: &mut Value, asset: &str, venue: &str) {
    if let Some(p) = proof(r, asset, venue) {
        if p["state"] == "applied" {
            fee["asset"] = json!("BNB");
            fee["paid"] = p["quotedBnb"].clone();
        }
        fee["bnbDiscount"] = p;
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    before: Option<i64>,
}
pub async fn customer(
    State(app): State<App>,
    h: HeaderMap,
    Query(q): Query<Page>,
) -> Result<Json<Value>> {
    let mut c = app.db.begin().await?;
    let u = auth::user(&mut c, &h).await?;
    ensure(u.role == "customer", "请使用顾客账户")?;
    let before = q.before.unwrap_or(i64::MAX);
    ensure(before > 0, "手续费分页位置无效")?;
    let mut data = preference(&mut c, &u.id).await?;
    data["owner"] = json!(u.id);
    data["availableBnb"] = json!(fmt(balance(&mut c, &u.id, "spot", "BNB").await?.0));
    data["futures"]["availableBnb"] = json!(fmt(balance(&mut c, &u.id, "futures", "BNB").await?.0));
    let rows=sqlx::query("SELECT p.*,x.paid,x.waived,o.venue,o.intent,o.side,o.symbol,o.wallet FROM bnb_fee_fills b JOIN bnb_fee_proofs p ON p.bnb_id=b.seq JOIN trade_fill_fees x ON x.fill_seq=b.fill_seq AND x.order_id=b.order_id JOIN orders o ON o.id=b.order_id AND o.uid=b.uid
        WHERE b.uid=? AND b.seq<? ORDER BY b.seq DESC LIMIT 21").bind(&u.id).bind(before).fetch_all(&mut *c).await?;
    data["items"]=json!(rows.iter().take(20).map(|r|json!({"id":r.get::<i64,_>("bnb_id").to_string(),"fill":r.get::<i64,_>("bnb_fill").to_string(),
        "order":r.get::<&str,_>("bnb_order"),"wallet":r.get::<&str,_>("wallet"),"symbol":r.get::<&str,_>("symbol"),"side":r.get::<&str,_>("side"),
        "venue":r.get::<&str,_>("venue"),"intent":r.get::<&str,_>("intent"),
        "discount":proof(r,asset_for(r.get("venue"),r.get("side"),r.get("symbol")),r.get("venue"))})).collect::<Vec<_>>());
    data["next"] = json!((rows.len() > 20).then(|| rows[19].get::<i64, _>("bnb_id").to_string()));
    Ok(Json(data))
}

pub(crate) async fn archive(c: &mut SqliteConnection) -> Result<()> {
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='spot_reference_history')",
    )
    .fetch_one(&mut *c)
    .await?
    {
        sqlx::query("CREATE TEMP VIEW IF NOT EXISTS spot_reference_history AS SELECT symbol,observed_ms,price FROM mark_samples").execute(&mut *c).await?;
    }
    let objects: i64 =
        sqlx::query_scalar("SELECT count(*) FROM main.sqlite_schema WHERE name GLOB 'bnb_fee_*'")
            .fetch_one(&mut *c)
            .await?;
    if objects == 0 {
        // Supply empty temporary relations when inspecting a pre-discount archive.
        // The original ledger remains read-only.
        for ddl in include_str!("../../../bnb_fees.sql")
            .split(';')
            .map(str::trim)
        {
            if let Some(table) = ddl.strip_prefix("CREATE TABLE IF NOT EXISTS ") {
                sqlx::query(&format!("CREATE TEMP TABLE {table}"))
                    .execute(&mut *c)
                    .await?;
            }
        }
    } else if !sqlx::query_scalar::<_,bool>("SELECT EXISTS(SELECT 1 FROM pragma_table_info('bnb_fee_preferences') WHERE name='futures_enabled')").fetch_one(&mut *c).await? {
        sqlx::query("CREATE TEMP VIEW IF NOT EXISTS bnb_fee_preferences AS SELECT p.*,NULL futures_enabled FROM main.bnb_fee_preferences p")
            .execute(c).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::Connection;

    #[test]
    fn quote_rounds_once_and_rejects_unusable_dust() {
        assert_eq!(
            converted(10_000, 2_000 * SCALE, 400 * SCALE, "spot"),
            Some(37_500)
        );
        assert_eq!(converted(2, SCALE, SCALE, "spot"), Some(2));
        assert_eq!(converted(1, 70_000_000, SCALE, "spot"), None);
        assert_eq!(converted(1, 1, MAX_FIXED, "spot"), None);
        assert_eq!(converted(i64::MAX, MAX_FIXED, 1, "spot"), None);
        assert_eq!(
            converted(MAX_FIXED, MAX_FIXED, MAX_FIXED, "spot"),
            Some(MAX_FIXED / 4 * 3)
        );
    }

    #[tokio::test]
    async fn captured_window_excludes_late_observations_and_stale_or_future_prices() {
        let mut db = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        sqlx::query(
            "CREATE TABLE spot_reference_history(symbol TEXT,observed_ms INTEGER,price INTEGER)",
        )
        .execute(&mut db)
        .await
        .unwrap();
        let at = 1_000_000;
        for (t, p) in [
            (at - WINDOW - 1, 1),
            (at - 800, 400),
            (at - 100, 420),
            (at + 1, 900),
        ] {
            sqlx::query("INSERT INTO spot_reference_history VALUES('BNB',?,?)")
                .bind(t)
                .bind(p)
                .execute(&mut db)
                .await
                .unwrap();
        }
        assert_eq!(
            average(&mut db, "BNB", at, at).await.unwrap(),
            (410, at - 100)
        );
        sqlx::query("INSERT INTO spot_reference_history VALUES('BNB',?,360)")
            .bind(at - 10)
            .execute(&mut db)
            .await
            .unwrap();
        assert_eq!(
            average(&mut db, "BNB", at, at - 100).await.unwrap(),
            (410, at - 100)
        );
        assert_eq!(
            average(&mut db, "BNB", at + WINDOW + 2, at + WINDOW + 2)
                .await
                .unwrap(),
            (0, 0)
        );
    }
}
