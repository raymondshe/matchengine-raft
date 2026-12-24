use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use sqlx::{
    Column, Connection, Row, SqliteConnection, SqlitePool, TypeInfo, ValueRef,
    sqlite::{
        SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteRow, SqliteSynchronous,
    },
};
use std::{
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub type Result<T> = std::result::Result<T, Error>;
#[derive(Clone)]
pub struct Error(pub StatusCode, pub String);
impl std::fmt::Debug for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.0, self.1)
    }
}
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"error":self.1}))).into_response()
    }
}
impl From<sqlx::Error> for Error {
    fn from(e: sqlx::Error) -> Self {
        if let sqlx::Error::RowNotFound = e {
            return bad("记录不存在");
        }
        if e.as_database_error()
            .is_some_and(|e| e.is_unique_violation())
        {
            return bad("记录已存在或已处理");
        }
        if e.as_database_error().and_then(|db| db.code()).as_deref() == Some("13") {
            eprintln!("database: {e}");
            return unavailable("账本存储空间不足，请先核对原回执，再按原编号重试");
        }
        eprintln!("database: {e}");
        Error(StatusCode::INTERNAL_SERVER_ERROR, "数据库操作失败".into())
    }
}
pub fn bad(s: &str) -> Error {
    Error(StatusCode::UNPROCESSABLE_ENTITY, s.into())
}
pub fn denied(s: &str) -> Error {
    Error(StatusCode::FORBIDDEN, s.into())
}
pub fn unavailable(s: &str) -> Error {
    Error(StatusCode::SERVICE_UNAVAILABLE, s.into())
}
pub async fn limited_body(mut response: reqwest::Response, maximum: usize) -> Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|n| n > maximum as u64)
    {
        return Err(unavailable("行情来源返回的数据超出范围"));
    }
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| unavailable("行情数据传输中断"))?
    {
        if chunk.len() > maximum - body.len() {
            return Err(unavailable("行情来源返回的数据超出范围"));
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}
pub fn ensure(ok: bool, s: &str) -> Result<()> {
    if ok { Ok(()) } else { Err(bad(s)) }
}
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}
pub fn id() -> String {
    uuid::Uuid::new_v4().to_string()
}
pub fn digest(s: &[u8]) -> String {
    hex::encode(Sha256::digest(s))
}
pub const SCALE: i64 = 100_000_000;
pub const MAX_FIXED: i64 = 100_000_000_000_000_000;
pub const POOL: &str = "@reserve";
pub const BASES: [&str; 4] = ["BTC", "ETH", "BNB", "SOL"];
pub fn text<'a>(v: &'a Value, k: &str, max: usize) -> Result<&'a str> {
    let s = v.get(k).and_then(Value::as_str).unwrap_or("").trim();
    ensure(
        !s.is_empty() && s.chars().count() <= max && !s.contains('\0'),
        &format!("请检查字段 {k}"),
    )?;
    Ok(s)
}
pub fn choice<'a>(v: &'a Value, k: &str, options: &[&str]) -> Result<&'a str> {
    let s = text(v, k, 40)?;
    ensure(options.contains(&s), &format!("不支持的 {k}"))?;
    Ok(s)
}
pub(crate) fn decimal_atoms(s: &str) -> Result<i64> {
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    ensure(
        (!whole.is_empty() || !frac.is_empty())
            && whole.bytes().all(|c| c.is_ascii_digit())
            && frac.len() <= 8
            && frac.bytes().all(|c| c.is_ascii_digit()),
        "金额需要正数，最多八位小数",
    )?;
    let integral = if whole.is_empty() { "0" } else { whole };
    integral
        .parse::<i64>()
        .ok()
        .and_then(|i| i.checked_mul(SCALE))
        .and_then(|i| i.checked_add(format!("{frac:0<8}").parse::<i64>().ok()?))
        .ok_or_else(|| bad("金额超出范围"))
}
pub fn nonnegative_fixed(s: &str) -> Result<i64> {
    let n = decimal_atoms(s)?;
    ensure(n <= MAX_FIXED, "金额超出范围")?;
    Ok(n)
}
pub fn fixed(s: &str) -> Result<i64> {
    let n = nonnegative_fixed(s)?;
    ensure(n > 0, "金额超出范围")?;
    Ok(n)
}
pub fn number(v: &Value, k: &str) -> Result<i64> {
    fixed(text(v, k, 32)?)
}
pub fn fmt(n: i64) -> String {
    fmt_wide(i128::from(n))
}
pub fn fmt_wide(n: i128) -> String {
    let abs = n.abs();
    let s = format!(
        "{}{}.{:08}",
        if n < 0 { "-" } else { "" },
        abs / SCALE as i128,
        abs % SCALE as i128
    );
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}
pub fn mul(a: i64, b: i64, d: i64) -> Result<i64> {
    ensure(d > 0, "精度错误")?;
    i64::try_from((a as i128) * (b as i128) / (d as i128)).map_err(|_| bad("金额超出范围"))
}
pub fn notional(q: i64, p: i64) -> Result<i64> {
    mul(q, p, SCALE)
}
pub fn base(v: &Value) -> Result<&str> {
    choice(v, "symbol", &BASES)
}
pub fn asset(v: &Value) -> Result<&str> {
    choice(v, "asset", &["USDT", "BTC", "ETH", "BNB", "SOL"])
}
pub fn wallet(s: &str) -> bool {
    matches!(s, "funding" | "spot" | "futures")
        || s.strip_prefix("margin:")
            .is_some_and(|x| BASES.contains(&x))
}
#[derive(Clone)]
pub struct App {
    pub test_login_scope: Option<String>,
    pub device_signature_required: bool,
    pub db: SqlitePool,
    pub writer: SqlitePool,
    pub trade_reads: SqlitePool,
    pub audits: crate::audit_reads::Reports,
    pub wal: crate::ledger_wal::Wal,
    pub trading_queue: crate::trading_queue::Queue,
    pub sandbox: bool,
    pub sandbox_bitget: bool,
    pub dual_http: Option<reqwest::Client>,
    pub merchant_refund_hold_secs: u32,
    pub mail: Arc<crate::security_mail::Mail>,
    pub dummy_hash: String,
    pub http: reqwest::Client,
    pub lan_http: reqwest::Client,
    pub c2c_reference: crate::c2c_floating::feed::Feed,
    pub reference_status: Arc<crate::trade::references::FeedStatus>,
    pub device_challenges: Arc<crate::auth::device_proof::Challenges>,
    pub android_hardware: Arc<crate::auth::android::Service>,
    pub limits: Arc<Mutex<crate::auth::RateWindow>>,
    pub chains: crate::chain::Config,
    pub payout: Arc<crate::withdrawals::Config>,
    pub payout_authority: Arc<ring::signature::Ed25519KeyPair>,
    pub tickers: Arc<crate::candles::tickers::Hub>,
    pub candle_cache: Arc<crate::candles::Cache>,
    pub alert_feeds: Arc<crate::alert_feed::Feeds>,
    pub streams: Arc<crate::candle_stream::Hub>,
    pub account_streams: Arc<crate::account_stream::Hub>,
    pub depth: Arc<crate::depth::Hub>,
    pub position_values: crate::position_pages::ValuationCache,
    pub close_totals: moka::future::Cache<String, crate::perp_close::Totals>,
    pub fill_totals: moka::future::Cache<String, crate::order_fills::Totals>,
    pub market_cursor_key: Arc<ring::hmac::Key>,
    pub authenticator_keys: Arc<crate::auth::authenticator::Keys>,
    pub archive: Arc<crate::archive::Archive>,
}
pub fn upstream_clients() -> Result<(reqwest::Client, reqwest::Client)> {
    let make = || reqwest::Client::builder().timeout(Duration::from_secs(8));
    Ok((
        make().build().map_err(|_| bad("HTTP 初始化失败"))?,
        make()
            .no_proxy()
            .build()
            .map_err(|_| bad("本地 HTTP 初始化失败"))?,
    ))
}
// Local chain nodes use the LAN even when a system proxy serves public endpoints.
pub fn upstream_client<'a>(
    origin: &str,
    remote: &'a reqwest::Client,
    lan: &'a reqwest::Client,
) -> &'a reqwest::Client {
    let local = reqwest::Url::parse(origin)
        .ok()
        .and_then(|url| url.host_str().map(str::to_owned))
        .is_some_and(|host| {
            if host == "localhost" || host.ends_with(".localhost") || host.ends_with(".local") {
                return true;
            }
            match host.trim_matches(['[', ']']).parse::<std::net::IpAddr>() {
                Ok(std::net::IpAddr::V4(ip)) => {
                    ip.is_loopback() || ip.is_private() || ip.is_link_local()
                }
                Ok(std::net::IpAddr::V6(ip)) => {
                    ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()
                }
                Err(_) => false,
            }
        });
    if local { lan } else { remote }
}
impl App {
    pub fn environment(&self) -> &'static str {
        if self.sandbox {
            "c2c-sandbox"
        } else if self.chains.native.sol_anchor.is_some() {
            "sol-lab"
        } else if self.chains.native.btc_anchor.is_some() {
            "btc-regtest"
        } else if self.chains.tron_policy.private() {
            "tron-lab"
        } else {
            "platform"
        }
    }
    pub fn upstream(&self, origin: &str) -> &reqwest::Client {
        upstream_client(origin, &self.http, &self.lan_http)
    }
}
pub fn ledger_pool(connections: u32) -> SqlitePoolOptions {
    SqlitePoolOptions::new()
        .max_connections(connections)
        // SQLx pings the worker before this hook, after any rollback queued on drop.
        // SQLITE_FULL can end the SQLite transaction before SQLx updates its depth.
        .before_acquire(|conn, _| Box::pin(async move { Ok(!conn.is_in_transaction()) }))
}
pub fn check_sqlite_runtime() -> Result<()> {
    ensure(
        rusqlite::version_number() >= 3_054_000,
        "账本与备份需要 SQLite 3.54.0 或更新版本",
    )
}
pub async fn open_db(
    path: &Path,
    sandbox: bool,
    tron_lab: Option<&crate::tron_wire::Policy>,
    btc_anchor: Option<&str>,
    sol_genesis: Option<&str>,
) -> Result<SqlitePool> {
    if let Some(dir) = path.parent()
        && !dir.as_os_str().is_empty()
        && !dir.exists()
    {
        std::fs::create_dir_all(dir).map_err(|_| bad("无法创建数据库目录"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
                .map_err(|_| bad("无法保护数据库目录"))?;
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .mode(0o600)
            .open(path)
            .map_err(|_| bad("无法打开数据库文件"))?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .map_err(|_| bad("无法保护数据库文件"))?;
    }
    let opts = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Full)
        .pragma("journal_size_limit", "16777216")
        .busy_timeout(Duration::from_secs(8));
    let pool = ledger_pool(8).connect_with(opts).await?;
    let mut tx = pool.begin_with("BEGIN IMMEDIATE").await?;
    if sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='ledger_authority')",
    )
    .fetch_one(&mut *tx)
    .await?
    {
        let state: Option<String> =
            sqlx::query_scalar("SELECT state FROM ledger_authority WHERE singleton=1")
                .fetch_optional(&mut *tx)
                .await?;
        ensure(
            state.as_deref() == Some("active"),
            "此账本已停止写入或仍在恢复核对，无法启动资金业务",
        )?;
    }
    // SQLite persists this marker across restart, backup and file renames.
    let marker: i64 = sqlx::query_scalar("PRAGMA application_id")
        .fetch_one(&mut *tx)
        .await?;
    let expected = if sandbox {
        0x43534332
    } else if tron_lab.is_some() {
        0x54524c31
    } else if sol_genesis.is_some() {
        0x534f4c31
    } else if btc_anchor.is_some() {
        0x42545231
    } else {
        0
    };
    let original = crate::ledger::original_marker(marker);
    if original != expected && !(expected == 0 && original == crate::ledger::SIGNED_PLATFORM) {
        let empty: bool = sqlx::query_scalar(
            "SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema WHERE name NOT GLOB 'sqlite_*')",
        )
        .fetch_one(&mut *tx)
        .await?;
        ensure(
            marker == 0 && expected != 0 && empty,
            "平台库、C2C 联调库和各网络验证链各自使用单独的账本，请核对数据库路径",
        )?;
        sqlx::query(&format!("PRAGMA application_id={expected}"))
            .execute(&mut *tx)
            .await?;
    }
    crate::order_limits::before_legacy_rebuild(&mut tx).await?;
    sqlx::raw_sql(include_str!("../schema.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../native_deposits.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../withdrawals.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../withdrawal_book.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../tron_withdrawals.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../btc_withdrawals.sql"))
        .execute(&mut *tx)
        .await?;
    let sol_reserves_existed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name='sol_source_reserves')",
    )
    .fetch_one(&mut *tx)
    .await?;
    sqlx::raw_sql(include_str!("../sol_withdrawals.sql"))
        .execute(&mut *tx)
        .await?;
    if !sol_reserves_existed {
        sqlx::query("INSERT INTO sol_source_reserves SELECT p.genesis,p.source,SUM(w.amount*10+p.fee_lamports),COUNT(*) FROM sol_payouts p JOIN withdrawals w ON w.id=p.wid WHERE p.final_revision IS NULL GROUP BY p.genesis,p.source").execute(&mut *tx).await?;
    }
    if let Some(genesis) = sol_genesis {
        sqlx::query("INSERT OR IGNORE INTO sol_lab_identity VALUES(1,?)")
            .bind(genesis)
            .execute(&mut *tx)
            .await?;
        let stored: String =
            sqlx::query_scalar("SELECT genesis FROM sol_lab_identity WHERE singleton=1")
                .fetch_one(&mut *tx)
                .await?;
        ensure(stored == genesis, "SOL 测试账本已绑定其他创世区块")?;
    }
    if let Some(anchor) = btc_anchor {
        sqlx::query("INSERT OR IGNORE INTO btc_lab_identity VALUES(1,?)")
            .bind(anchor)
            .execute(&mut *tx)
            .await?;
        let id: String =
            sqlx::query_scalar("SELECT anchor FROM btc_lab_identity WHERE singleton=1")
                .fetch_one(&mut *tx)
                .await?;
        ensure(id == anchor, "BTC 回归账本已绑定其他链")?;
    }
    if let Some(policy) = tron_lab {
        sqlx::query("INSERT OR IGNORE INTO tron_lab_identity VALUES(1,?,?)")
            .bind(&policy.genesis)
            .bind(&policy.token)
            .execute(&mut *tx)
            .await?;
        let id: (String, String) =
            sqlx::query_as("SELECT genesis,token FROM tron_lab_identity WHERE singleton=1")
                .fetch_one(&mut *tx)
                .await?;
        ensure(
            id.0 == policy.genesis && id.1 == policy.token,
            "私链账本已绑定其他创世区块或代币合约",
        )?;
    }
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM payout_approval_authority WHERE singleton=1)",
    )
    .fetch_one(&mut *tx)
    .await?
    {
        use ring::rand::SecureRandom;
        let mut seed = [0u8; 32];
        ring::rand::SystemRandom::new()
            .fill(&mut seed)
            .map_err(|_| bad("无法创建出款审批密钥"))?;
        sqlx::query("INSERT INTO payout_approval_authority VALUES(1,?)")
            .bind(seed.as_slice())
            .execute(&mut *tx)
            .await?;
    }
    crate::margin::install(&mut tx).await?;
    if !sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT 1 FROM ledger_authority WHERE singleton=1)",
    )
    .fetch_one(&mut *tx)
    .await?
    {
        use ring::rand::SecureRandom;
        let mut seed = zeroize::Zeroizing::new([0u8; 32]);
        ring::rand::SystemRandom::new()
            .fill(seed.as_mut())
            .map_err(|_| bad("无法生成账本备份签名密钥"))?;
        sqlx::query("INSERT INTO ledger_authority(singleton,seed) VALUES(1,?)")
            .bind(seed.as_slice())
            .execute(&mut *tx)
            .await?;
    }
    crate::c2c_reviews::migrate(&mut tx).await?;
    crate::c2c_express::install(&mut tx).await?;
    crate::c2c_ads::install(&mut tx).await?;
    crate::merchant_exits::install(&mut tx).await?;
    sqlx::raw_sql(include_str!("../c2c_receipts.sql"))
        .execute(&mut *tx)
        .await?;
    crate::c2c_offers::install(&mut tx).await?;
    crate::c2c_appeals::install(&mut tx).await?;
    crate::c2c_cancellations::install(&mut tx).await?;
    crate::c2c_release_wait::install(&mut tx).await?;
    crate::c2c_floating::install(&mut tx).await?;

    sqlx::query("INSERT OR IGNORE INTO market_cursor_key VALUES(1,?)")
        .bind(rand::random::<[u8; 32]>().to_vec())
        .execute(&mut *tx)
        .await?;
    if sqlx::query("INSERT OR IGNORE INTO c2c_channel_migration(id) VALUES(1)")
        .execute(&mut *tx)
        .await?
        .rows_affected()
        == 1
    {
        sqlx::raw_sql("INSERT OR IGNORE INTO c2c_ad_channels(ad,channel) SELECT id,'alipay' FROM ads WHERE instr(method,'支付宝')>0;
INSERT OR IGNORE INTO c2c_ad_channels(ad,channel) SELECT id,'wechat' FROM ads WHERE instr(method,'微信')>0;
INSERT OR IGNORE INTO c2c_ad_channels(ad,channel) SELECT id,'bank' FROM ads WHERE instr(method,'银行')>0;").execute(&mut *tx).await?;
    }
    let taker_recorded: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('fills') WHERE name='taker_side')",
    )
    .fetch_one(&mut *tx)
    .await?;
    if !taker_recorded {
        sqlx::query(
            "ALTER TABLE fills ADD COLUMN taker_side TEXT CHECK(taker_side IN ('buy','sell'))",
        )
        .execute(&mut *tx)
        .await?;
    }
    let has_milliseconds: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('fills') WHERE name='subsecond_ms')",
    )
    .fetch_one(&mut *tx)
    .await?;
    if !has_milliseconds {
        sqlx::query("ALTER TABLE fills ADD COLUMN subsecond_ms INTEGER CHECK(subsecond_ms IS NULL OR (typeof(subsecond_ms)='integer' AND subsecond_ms BETWEEN 0 AND 999))")
            .execute(&mut *tx).await?;
    }
    sqlx::query("CREATE TABLE IF NOT EXISTS fill_bar_version(version INTEGER PRIMARY KEY)")
        .execute(&mut *tx)
        .await?;
    let version: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(version),0) FROM fill_bar_version")
        .fetch_one(&mut *tx)
        .await?;
    ensure(
        (0..=2).contains(&version),
        "成交图表数据库版本超过当前程序支持范围",
    )?;
    if version < 2 {
        if version == 1 {
            // Only derived market data is replaced. The entire upgrade commits with its version.
            sqlx::raw_sql("DROP TRIGGER fill_bar_insert; DROP TRIGGER fill_bar_delete; DROP TRIGGER fill_bar_update;
                DROP VIEW fill_bar_input; DROP VIEW fill_bar_rebuild; DROP TABLE fill_bars; DELETE FROM fill_bar_version;")
                .execute(&mut *tx).await?;
        }
        sqlx::raw_sql(include_str!("../candle_schema.sql"))
            .execute(&mut *tx)
            .await?;
        sqlx::query("INSERT INTO fill_bar_input SELECT venue,symbol,span,created/span*span,created,seq,price,quantity,aggressor,quote_hi,quote_lo FROM fill_bar_ticks CROSS JOIN fill_bar_spans")
            .execute(&mut *tx).await?;
        sqlx::query("INSERT INTO fill_bar_version VALUES(2)")
            .execute(&mut *tx)
            .await?;
    }
    // Create and backfill the private projection in the same startup transaction as its triggers.
    let private_index: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='account_ticks')",
    )
    .fetch_one(&mut *tx)
    .await?;
    sqlx::raw_sql(include_str!("../account_candles.sql"))
        .execute(&mut *tx)
        .await?;
    if !private_index {
        sqlx::query("INSERT INTO account_ticks SELECT * FROM account_tick_input")
            .execute(&mut *tx)
            .await?;
    }
    sqlx::raw_sql(include_str!("../position_risk.sql"))
        .execute(&mut *tx)
        .await?;
    crate::position_exits::install(&mut tx).await?;
    let has_amendments: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('orders') WHERE name='amend_seq')",
    )
    .fetch_one(&mut *tx)
    .await?;
    if !has_amendments {
        sqlx::query("ALTER TABLE orders ADD COLUMN queue_anchor INTEGER")
            .execute(&mut *tx)
            .await?;
        sqlx::query("ALTER TABLE orders ADD COLUMN amend_seq INTEGER NOT NULL DEFAULT 0")
            .execute(&mut *tx)
            .await?;
        sqlx::query("ALTER TABLE orders ADD COLUMN amend_count INTEGER NOT NULL DEFAULT 0")
            .execute(&mut *tx)
            .await?;
    }
    let has_order_policy: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('orders') WHERE name='time_in_force')",
    )
    .fetch_one(&mut *tx)
    .await?;
    if !has_order_policy {
        sqlx::query("ALTER TABLE orders ADD COLUMN time_in_force TEXT NOT NULL DEFAULT 'GTC' CHECK(time_in_force IN ('GTC','IOC','FOK','POST_ONLY'))")
            .execute(&mut *tx).await?;
        sqlx::query("UPDATE orders SET time_in_force='IOC' WHERE kind='market'")
            .execute(&mut *tx)
            .await?;
    }
    sqlx::raw_sql(include_str!("../order_amendments.sql"))
        .execute(&mut *tx)
        .await?;
    let has_amend_policy: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('order_amendments') WHERE name='time_in_force')",
    ).fetch_one(&mut *tx).await?;
    if !has_amend_policy {
        sqlx::query("ALTER TABLE order_amendments ADD COLUMN time_in_force TEXT NOT NULL DEFAULT 'GTC' CHECK(time_in_force IN ('GTC','POST_ONLY'))")
            .execute(&mut *tx).await?;
    }
    let has_fill_bounds: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM pragma_table_info('order_amendments') WHERE name='after_fill_seq')",
    )
    .fetch_one(&mut *tx)
    .await?;
    if !has_fill_bounds {
        sqlx::query("ALTER TABLE order_amendments ADD COLUMN after_fill_seq INTEGER")
            .execute(&mut *tx)
            .await?;
        sqlx::query("ALTER TABLE order_amendments ADD COLUMN through_fill_seq INTEGER")
            .execute(&mut *tx)
            .await?;
    }
    crate::trade::iceberg::install(&mut tx, marker).await?;
    let has_depth: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND name='depth_levels')",
    )
    .fetch_one(&mut *tx)
    .await?;
    sqlx::raw_sql(include_str!("../depth.sql"))
        .execute(&mut *tx)
        .await?;
    if !has_depth {
        // Build one row per legacy price. Summing the split parts also handles a level wider than i64 atoms.
        sqlx::query("INSERT INTO depth_levels SELECT venue,symbol,side,price,
            SUM(book_left/100000000)+SUM(book_left%100000000)/100000000,SUM(book_left%100000000)%100000000
            FROM orders JOIN users ON users.id=orders.uid WHERE state='open' AND remaining>0 AND frozen=0 AND banned=0
            GROUP BY venue,symbol,side,price")
            .execute(&mut *tx).await?;
        sqlx::query("INSERT INTO depth_books SELECT venue,symbol,1,? FROM depth_levels GROUP BY venue,symbol")
            .bind(now_ms()).execute(&mut *tx).await?;
    }
    sqlx::raw_sql(include_str!("../depth_changes.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../android_attestation.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../balance_sizing.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../spot_conditions.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../position_margin.sql"))
        .execute(&mut *tx)
        .await?;
    crate::position_margin::leverage::install(&mut tx).await?;
    crate::position_margin::leverage::batches::install(&mut tx).await?;
    crate::position_margin::reverse::install(&mut tx).await?;
    crate::position_margin::reduce::install(&mut tx).await?;
    crate::perp_funding::install(&mut tx).await?;
    sqlx::raw_sql(include_str!("../position_close_all.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::query("INSERT OR IGNORE INTO position_risk_bounds(id,symbol) SELECT id,symbol FROM contracts WHERE state='open'")
        .execute(&mut *tx).await?;
    crate::position_risk::index_pending(&mut tx, None).await?;
    sqlx::query("INSERT OR IGNORE INTO users(id,login,nick,hash,role,created) VALUES(?,?,?,?,?,?)")
        .bind(POOL)
        .bind("#reserve")
        .bind("平台资金池")
        .bind("disabled")
        .bind("customer")
        .bind(now())
        .execute(&mut *tx)
        .await?;
    crate::trade::prevention::install(&mut tx).await?;
    crate::support::install(&mut tx).await?;
    crate::support::photos::install(&mut tx).await?;
    sqlx::raw_sql(include_str!("../support_quality.sql"))
        .execute(&mut *tx)
        .await?;
    crate::order_cancellations::install(&mut tx).await?;
    sqlx::raw_sql(include_str!("../order_deadlines.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../spot_peg_orders.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../price_matches.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../c2c_payees.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../c2c_incoming.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../c2c_fiat_refunds.sql"))
        .execute(&mut *tx)
        .await?;
    crate::perp_insurance::install(&mut tx).await?;
    sqlx::raw_sql(include_str!("../perp_risk_clearing.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../perp_adl.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../trade_commissions.sql"))
        .execute(&mut *tx)
        .await?;
    crate::trade::commissions::bnb::install(&mut tx).await?;
    crate::trade::commissions::xlan::install(&mut tx).await?;
    crate::trade::commissions::vip::install(&mut tx).await?;
    crate::position_margin::guard::install(&mut tx).await?;
    crate::wallet_pay::install(&mut tx).await?;
    crate::notices::install(&mut tx).await?;
    crate::earn::install(&mut tx).await?;
    crate::xlan_drop::install(&mut tx).await?;
    crate::launchpool::install(&mut tx).await?;
    crate::margin::exit::install(&mut tx).await?;
    crate::margin::wallet_repay::install(&mut tx).await?;
    crate::margin::transfers::install(&mut tx).await?;
    crate::sandbox::assets::install(&mut tx, sandbox).await?;
    crate::perp_close::install(&mut tx).await?;
    crate::spot_conditions::lists::install(&mut tx).await?;
    sqlx::raw_sql(include_str!("../account_stream.sql"))
        .execute(&mut *tx)
        .await?;
    crate::spot_conditions::credit::install(&mut tx).await?;
    crate::spot_conditions::pegs::install(&mut tx).await?;
    crate::spot_conditions::trailing::install(&mut tx).await?;
    sqlx::raw_sql(include_str!("../c2c_blocks.sql"))
        .execute(&mut *tx)
        .await?;
    crate::c2c_experience::install(&mut tx).await?;
    crate::c2c_feedback::install(&mut tx).await?;
    crate::c2c_activity::install(&mut tx).await?;
    crate::c2c_ad_notes::install(&mut tx).await?;
    crate::c2c_fast::install(&mut tx).await?;
    crate::convert::install(&mut tx).await?;
    crate::position_exits::coverage::install(&mut tx).await?;
    crate::position_exits::entry::install(&mut tx).await?;
    crate::perp_conditions::install(&mut tx).await?;
    crate::position_exits::spread::install(&mut tx).await?;
    crate::c2c_business::install(&mut tx).await?;
    crate::c2c_taker_slots::install(&mut tx).await?;
    crate::order_limits::install(&mut tx).await?;
    crate::auth::activity::install(&mut tx).await?;
    crate::auth::admission::install(&mut tx).await?;
    sqlx::raw_sql(include_str!("../chart_executions.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../chart_drawings.sql"))
        .execute(&mut *tx)
        .await?;
    crate::spot_deliveries::install(&mut tx).await?;
    crate::spot_conditions::lists::install_proceeds(&mut tx).await?;
    crate::spot_conditions::lists::reductions::install(&mut tx).await?;
    sqlx::raw_sql(include_str!("../c2c_shortfalls.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../c2c_overpayments.sql"))
        .execute(&mut *tx)
        .await?;
    sqlx::raw_sql(include_str!("../quote_market.sql"))
        .execute(&mut *tx)
        .await?;
    crate::cooling::install(&mut tx).await?;
    crate::twap::install(&mut tx).await?;
    crate::grid::install(&mut tx).await?;
    crate::disconnect::install(&mut tx).await?;
    crate::outbound::install(&mut tx).await?;
    crate::scaled::install(&mut tx).await?;
    crate::position_close_all::targets::install(&mut tx).await?;
    crate::invite::install(&mut tx).await?;
    sqlx::raw_sql(include_str!("../account_statements.sql"))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(pool)
}
#[derive(Clone)]
pub struct User {
    pub id: String,
    pub role: String,
    pub frozen: bool,
    pub banned: bool,
    pub merchant: String,
}
impl User {
    pub fn active(&self) -> Result<()> {
        if self.banned || self.frozen {
            Err(denied("账户资金操作受限，可联系客服"))
        } else {
            Ok(())
        }
    }
    pub fn admin(&self) -> Result<()> {
        if self.role == "admin" && !self.banned && !self.frozen {
            Ok(())
        } else {
            Err(denied("需要管理员权限"))
        }
    }
    pub fn staff(&self) -> bool {
        matches!(self.role.as_str(), "admin" | "support") && !self.banned && !self.frozen
    }
}
pub fn money_key(k: &str) -> bool {
    matches!(
        k,
        "free"
            | "expiry_release"
            | "expiry_repaid"
            | "expired_quantity"
            | "held"
            | "free_delta"
            | "held_delta"
            | "free_after"
            | "held_after"
            | "amount"
            | "price"
            | "chart_trade_price"
            | "quantity"
            | "remaining"
            | "minimum"
            | "maximum"
            | "fiat"
            | "reserve"
            | "cost"
            | "margin"
            | "borrow_reserve"
            | "stp_prevented"
            | "iceberg_qty"
            | "book_left"
            | "principal_part"
            | "interest_part"
            | "principal"
            | "interest"
            | "long_margin"
            | "short_margin"
            | "entry"
            | "exit"
            | "pnl"
            | "volume"
            | "notional"
            | "total"
            | "borrowed"
            | "available"
            | "bond_required"
            | "bond_posted"
            | "claim_amount"
    )
}
pub fn row(r: SqliteRow) -> Value {
    let mut m = Map::new();
    for (i, c) in r.columns().iter().enumerate() {
        let k = c.name();
        let raw = r.try_get_raw(i).unwrap();
        let v = if raw.is_null() {
            Value::Null
        } else if raw.type_info().name() == "INTEGER" {
            let n: i64 = r.get(i);
            if money_key(k) {
                json!(fmt(n))
            } else {
                json!(n)
            }
        } else {
            json!(r.get::<String, _>(i))
        };
        m.insert(k.into(), v);
    }
    Value::Object(m)
}
pub async fn list(c: &mut SqliteConnection, sql: &str, binds: &[&str]) -> Result<Vec<Value>> {
    let mut q = sqlx::query(sql);
    for b in binds {
        q = q.bind(*b)
    }
    Ok(q.fetch_all(c).await?.into_iter().map(row).collect())
}
pub async fn balance(c: &mut SqliteConnection, uid: &str, w: &str, a: &str) -> Result<(i64, i64)> {
    Ok(
        sqlx::query_as("SELECT free,held FROM wallets WHERE uid=? AND wallet=? AND asset=?")
            .bind(uid)
            .bind(w)
            .bind(a)
            .fetch_optional(c)
            .await?
            .unwrap_or((0, 0)),
    )
}
pub async fn change(
    c: &mut SqliteConnection,
    uid: &str,
    w: &str,
    a: &str,
    (df, dh): (i64, i64),
    reference: &str,
    reason: &str,
) -> Result<()> {
    change_recorded(c, uid, w, a, (df, dh), reference, reason)
        .await
        .map(|_| ())
}
pub async fn change_recorded(
    c: &mut SqliteConnection,
    uid: &str,
    w: &str,
    a: &str,
    (df, dh): (i64, i64),
    reference: &str,
    reason: &str,
) -> Result<Option<i64>> {
    if df == 0 && dh == 0 {
        return Ok(None);
    }
    // Check bounds before SQLite computes the addition, including its integer overflow boundary.
    let bounds = |delta: i64| -> Result<(i64, i64)> {
        if delta < 0 {
            Ok((
                delta.checked_neg().ok_or_else(|| bad("余额超出范围"))?,
                i64::MAX,
            ))
        } else {
            Ok((0, i64::MAX - delta))
        }
    };
    let (min_free, max_free) = bounds(df)?;
    let (min_held, max_held) = bounds(dh)?;
    let updated=sqlx::query_as::<_,(i64,i64)>("UPDATE wallets SET free=free+?,held=held+?
        WHERE uid=? AND wallet=? AND asset=? AND free BETWEEN ? AND ? AND held BETWEEN ? AND ? RETURNING free,held")
        .bind(df).bind(dh).bind(uid).bind(w).bind(a).bind(min_free).bind(max_free).bind(min_held).bind(max_held)
        .fetch_optional(&mut *c).await?;
    let (f, h) = if let Some(row) = updated {
        row
    } else {
        let (f, h) = balance(c, uid, w, a).await?;
        let f = f.checked_add(df).ok_or_else(|| bad("余额超出范围"))?;
        let h = h.checked_add(dh).ok_or_else(|| bad("冻结额超出范围"))?;
        ensure(f >= 0 && h >= 0, "账户可用余额或冻结余额不足")?;
        // A valid balance that the indexed update did not find is a new subaccount.
        sqlx::query("INSERT INTO wallets(uid,wallet,asset,free,held) VALUES(?,?,?,?,?)")
            .bind(uid)
            .bind(w)
            .bind(a)
            .bind(f)
            .bind(h)
            .execute(&mut *c)
            .await?;
        (f, h)
    };
    let movement=sqlx::query("INSERT INTO movements(ref,uid,wallet,asset,free_delta,held_delta,free_after,held_after,reason,created) VALUES(?,?,?,?,?,?,?,?,?,?)").bind(reference).bind(uid).bind(w).bind(a).bind(df).bind(dh).bind(f).bind(h).bind(reason).bind(now()).execute(c).await?;
    Ok(Some(movement.last_insert_rowid()))
}
pub async fn audit(
    c: &mut SqliteConnection,
    actor: &str,
    action: &str,
    target: &str,
    reason: &str,
) -> Result<()> {
    sqlx::query("INSERT INTO audit(actor,action,target,reason,created) VALUES(?,?,?,?,?)")
        .bind(actor)
        .bind(action)
        .bind(target)
        .bind(reason)
        .bind(now())
        .execute(c)
        .await?;
    Ok(())
}

#[cfg(test)]
mod balance_tests {
    use super::*;
    use sqlx::Connection;

    #[tokio::test]
    async fn trading_and_backup_use_the_same_patched_sqlite_engine() {
        check_sqlite_runtime().unwrap();
        const IDENTIFY: &str = "SELECT sqlite_version(), sqlite_source_id()";
        let mut writer = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        let trading: (String, String) = sqlx::query_as(IDENTIFY)
            .fetch_one(&mut writer)
            .await
            .unwrap();
        let reader = rusqlite::Connection::open_in_memory().unwrap();
        let backup: (String, String) = reader
            .query_row(IDENTIFY, [], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap();
        assert_eq!(trading, backup);
        assert_eq!(trading.0, rusqlite::version());
    }

    #[tokio::test]
    async fn recovers_after_sqlite_rolls_back_a_full_database() {
        let folder = tempfile::tempdir().unwrap();
        let options = SqliteConnectOptions::new()
            .filename(folder.path().join("ledger.db"))
            .create_if_missing(true);
        let pool = ledger_pool(1).connect_with(options).await.unwrap();
        sqlx::raw_sql("CREATE TABLE receipts(id INTEGER PRIMARY KEY, payload BLOB); INSERT INTO receipts VALUES(1,X'01');")
            .execute(&pool).await.unwrap();
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query("PRAGMA max_page_count=4")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("INSERT INTO receipts VALUES(2,X'02')")
            .execute(&mut *tx)
            .await
            .unwrap();
        let err = sqlx::query("INSERT INTO receipts VALUES(3,zeroblob(65536))")
            .execute(&mut *tx)
            .await
            .unwrap_err();
        assert_eq!(
            err.as_database_error().and_then(|e| e.code()).as_deref(),
            Some("13")
        );
        assert_eq!(Error::from(err).0, StatusCode::SERVICE_UNAVAILABLE);
        drop(tx);
        let mut retry = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        let ids: Vec<i64> = sqlx::query_scalar("SELECT id FROM receipts ORDER BY id")
            .fetch_all(&mut *retry)
            .await
            .unwrap();
        assert_eq!(ids, [1]);
        sqlx::query("INSERT INTO receipts VALUES(2,X'02')")
            .execute(&mut *retry)
            .await
            .unwrap();
        retry.commit().await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM receipts")
                .fetch_one(&pool)
                .await
                .unwrap(),
            2
        );
        pool.close().await;
    }

    #[tokio::test]
    async fn ledger_changes_keep_integer_limits_and_do_not_create_negative_accounts() {
        let mut conn = SqliteConnection::connect("sqlite::memory:").await.unwrap();
        sqlx::raw_sql(include_str!("../schema.sql"))
            .execute(&mut conn)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO users(id,login,nick,hash,created) VALUES('one','one','one','test',0)",
        )
        .execute(&mut conn)
        .await
        .unwrap();
        let mut tx = conn.begin().await.unwrap();
        for amount in [(i64::MAX - 2, 0), (2, 0)] {
            change(
                &mut tx,
                "one",
                "funding",
                "USDT",
                amount,
                "test",
                "金额边界",
            )
            .await
            .unwrap();
        }
        assert!(
            change(&mut tx, "one", "funding", "USDT", (1, 0), "test", "溢出")
                .await
                .is_err()
        );
        change(
            &mut tx,
            "one",
            "funding",
            "USDT",
            (-i64::MAX, i64::MAX),
            "test",
            "冻结",
        )
        .await
        .unwrap();
        for delta in [(0, 1), (-1, 0), (0, i64::MIN)] {
            assert!(
                change(&mut tx, "one", "funding", "USDT", delta, "test", "金额边界")
                    .await
                    .is_err()
            );
        }
        assert!(
            change(&mut tx, "one", "spot", "ETH", (-1, 0), "test", "空账户")
                .await
                .is_err()
        );
        assert_eq!(
            balance(&mut tx, "one", "funding", "USDT").await.unwrap(),
            (0, i64::MAX)
        );
        let moves: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM movements")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let wallets: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM wallets")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        assert_eq!((moves, wallets), (3, 1));
        tx.commit().await.unwrap();
    }
}
