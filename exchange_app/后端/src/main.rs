mod account_candles;
mod account_stream;
mod alert_feed;
mod alert_monitor;
mod api;
mod archive;
mod audit_reads;
mod auth;
mod btc_monitor;
mod btc_payout;
mod btc_wire;
mod c2c_activity;
mod c2c_ad_cleanup;
mod c2c_ad_history;
mod c2c_ad_notes;
mod c2c_ads;
mod c2c_appeals;
mod c2c_blocks;
mod c2c_business;
mod c2c_cancellations;
mod c2c_evidence;
mod c2c_excess_bonds;
mod c2c_experience;
mod c2c_express;
mod c2c_fast;
mod c2c_feedback;
mod c2c_floating;
mod c2c_incoming;
mod c2c_mail;
mod c2c_market;
mod c2c_offers;
mod c2c_orders;
mod c2c_payees;
mod c2c_pricing;
mod c2c_quote_proof;
mod c2c_receipts;
mod c2c_reconcile;
mod c2c_refunds;
mod c2c_release;
mod c2c_release_wait;
mod c2c_reviews;
mod c2c_shortfalls;
mod c2c_taker_slots;
mod candle_stream;
mod candle_trades;
mod candles;
mod chain;
mod convert;
mod cooling;
mod core;
mod depth;
mod disconnect;
mod earn;
mod funding_audit;
mod funding_cover;
mod funding_history;
mod funding_settlement;
mod futures_pnl;
mod grid;
mod invite;
mod launchpool;
mod ledger;
mod ledger_wal;
mod margin;
mod margin_orders;
mod margin_risk;
mod merchant;
mod merchant_exits;
mod native_deposits;
mod native_nodes;
mod native_scan;
mod notices;
mod order_amendments;
mod order_cancellations;
mod order_fills;
mod order_limits;
mod order_policy;
mod order_records;
mod outbound;
mod p2p;
mod payout_audit;
mod payout_evm;
mod payout_worker;
mod perp_close;
mod perp_conditions;
mod perp_funding;
mod perp_insurance;
mod portfolio;
mod position_close_all;
mod position_exits;
mod position_margin;
mod position_pages;
mod position_risk;
mod price_alerts;
mod recovery;
mod sandbox;
mod scaled;
mod security_mail;
mod sol_monitor;
mod sol_payout;
mod sol_wire;
mod spot_conditions;
mod spot_deliveries;
mod spot_stream;
mod statements;
mod support;
mod trade;
mod trading_queue;
mod trailing_stops;
mod tron_monitor;
mod tron_payout;
mod tron_wire;
mod twap;
mod wallet_pay;
mod withdrawal_book;
mod withdrawals;
mod xlan_drop;
use crate::core::*;
use axum::{
    Router,
    body::Body,
    extract::DefaultBodyLimit,
    http::{HeaderValue, Request},
    middleware,
    routing::{get, post},
};
use sqlx::SqlitePool;
use std::{
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use tower_http::services::ServeDir;
fn db_path() -> PathBuf {
    std::env::var_os("EXCHANGE_DB")
        .map(PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("var/exchange.sqlite3"))
}
async fn init_staff(db: &SqlitePool, path: &Path) -> Result<()> {
    let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
    let mut lines = String::new();
    for (role, name) in [("admin", "平台管理员"), ("support", "客服坐席")] {
        let exists: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE role=?")
            .bind(role)
            .fetch_one(&mut *tx)
            .await?;
        if exists > 0 {
            continue;
        }
        let password = format!(
            "{}{}",
            id().replace('-', "").get(..20).unwrap(),
            id().get(..8).unwrap()
        );
        let login = format!("ops_{}_{}", role, &id()[..8]);
        sqlx::query("INSERT INTO users(id,login,nick,hash,role,created) VALUES(?,?,?,?,?,?)")
            .bind(id())
            .bind(&login)
            .bind(name)
            .bind(auth::hash(password.clone()).await?)
            .bind(role)
            .bind(now())
            .execute(&mut *tx)
            .await?;
        lines += &format!("{name}\n账号 {login}\n密码 {password}\n\n");
    }
    if lines.is_empty() {
        println!("工作人员账户已存在，保留当前凭据");
        return Ok(());
    }
    let mut options = std::fs::OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(path)
        .map_err(|_| bad("初始凭据文件已存在或无法创建"))?;
    file.write_all(lines.as_bytes())
        .and_then(|_| file.sync_all())
        .map_err(|_| bad("初始凭据保存失败"))?;
    if let Err(e) = tx.commit().await {
        let _ = std::fs::remove_file(path);
        return Err(e.into());
    }
    println!("已创建工作人员账户，凭据位于 {}", path.display());
    Ok(())
}
async fn maintenance(a: App) {
    let mut t = tokio::time::interval(Duration::from_secs(8));
    t.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        t.tick().await;
        let result: Result<()> = async {
            let mut tx = a.writer.begin_with("BEGIN IMMEDIATE").await?;
            perp_funding::advance(&mut tx, now_ms()).await?;
            let changed = if trade::clearing::funding_barrier(&mut tx, now_ms())
                .await?
                .is_none()
            {
                trade::risk(&mut tx).await?
            } else {
                Vec::new()
            };
            tx.commit().await?;
            for symbol in changed {
                a.streams.wake("perp", &symbol);
            }
            Ok(())
        }
        .await;
        if let Err(e) = result {
            eprintln!("maintenance: {}", e.1)
        }
    }
}
async fn run() -> Result<()> {
    let cmd = std::env::args().nth(1).unwrap_or_else(|| "serve".into());
    if cmd == "check-perp-reference" {
        return trade::dual::preflight().await;
    }
    if cmd == "sign-withdrawal" {
        return payout_evm::sign_cli(std::env::args().skip(2).collect()).await;
    }
    if cmd == "verify-native-proof" {
        return native_nodes::proof_cli(std::env::args().skip(2).collect()).await;
    }
    let sandbox = cmd == "serve-c2c-sandbox";
    let tron_lab = matches!(cmd.as_str(), "serve-tron-lab" | "add-tron-lab-address");
    let btc_lab = matches!(
        cmd.as_str(),
        "serve-btc-regtest" | "add-btc-regtest-address"
    );
    let sol_lab = matches!(cmd.as_str(), "serve-sol-lab" | "add-sol-lab-address");
    let sol_genesis = if sol_lab {
        Some(sol_wire::local_genesis(
            &std::env::var("EXCHANGE_SOL_LAB_GENESIS")
                .map_err(|_| bad("请固定本地验证链的创世哈希"))?,
        )?)
    } else {
        None
    };
    let btc_anchor = if btc_lab {
        Some(btc_wire::regtest_anchor()?)
    } else {
        None
    };
    let local_policy = if tron_lab {
        Some(tron_wire::Policy::lab()?)
    } else {
        None
    };
    let path = if sol_lab {
        std::env::var_os("EXCHANGE_SOL_LAB_DB")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("var/sol-lab/exchange.sqlite3")
            })
    } else if btc_lab {
        std::env::var_os("EXCHANGE_BTC_REGTEST_DB")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("var/btc-regtest/exchange.sqlite3")
            })
    } else if tron_lab {
        std::env::var_os("EXCHANGE_TRON_LAB_DB")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("var/tron-lab/exchange.sqlite3")
            })
    } else if sandbox {
        std::env::var_os("EXCHANGE_SANDBOX_DB")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                Path::new(env!("CARGO_MANIFEST_DIR")).join("var/c2c-sandbox/exchange.sqlite3")
            })
    } else {
        db_path()
    };
    check_sqlite_runtime()?;
    if recovery::is_command(&cmd) {
        return recovery::cli(&cmd, &path, std::env::args().skip(2).collect()).await;
    }
    if cmd == "audit-convert" {
        return convert::audit::cli(&path).await;
    }
    if cmd == "audit-wallets" {
        return ledger::cli(&path);
    }
    if cmd == "withdrawal-approval-key" {
        return payout_evm::public_key(&path).await;
    }
    if cmd == "audit-c2c" {
        return c2c_reconcile::cli(&path).await;
    }
    if cmd == "audit-withdrawals" {
        return payout_audit::cli(&path).await;
    }
    if cmd == "verify-tron-withdrawal" {
        let wid = std::env::args()
            .nth(2)
            .ok_or_else(|| bad("用法 verify-tron-withdrawal 提币编号"))?;
        return tron_monitor::replay(&path, &wid).await;
    }
    if cmd == "audit-cancel-orders" {
        return order_cancellations::cli(&path).await;
    }
    if cmd == "audit-support" {
        return support::cli(&path).await;
    }
    if cmd == "audit-self-trades" {
        return trade::prevention::cli(&path).await;
    }
    if cmd == "audit-order-deadlines" {
        return trade::deadlines::audit(&path).await;
    }
    if cmd == "audit-spot-trailing" {
        return spot_conditions::trailing::audit::cli(&path).await;
    }
    if cmd == "audit-condition-pegs" {
        return spot_conditions::pegs::audit::cli(&path).await;
    }
    if cmd == "audit-spot-pegs" {
        return trade::spot_peg::cli(&path).await;
    }
    if cmd == "audit-price-matches" {
        return trade::price_match::audit(&path).await;
    }
    if cmd == "audit-spot-reductions" {
        return spot_conditions::reductions::cli(&path).await;
    }
    if cmd == "audit-close-all" {
        return position_close_all::cli(&path).await;
    }
    if cmd == "audit-account-protection" {
        return auth::protection::audit::cli(&path).await;
    }
    if cmd == "audit-perp-conditions" {
        return perp_conditions::reports::cli(&path).await;
    }
    if cmd == "audit-order-limits" {
        return order_limits::audit::cli(&path).await;
    }
    if cmd == "audit-device-activity" {
        return auth::activity::audit::cli(&path).await;
    }
    if cmd == "audit-entry-exits" {
        return position_exits::entry::reports::cli(&path).await;
    }
    if cmd == "audit-exit-coverage" {
        return position_exits::coverage::audit::cli(&path).await;
    }
    if cmd == "audit-perp-closes" {
        return perp_close::cli(&path).await;
    }
    if cmd == "audit-margin-calls" {
        return margin::calls::audit::cli(&path).await;
    }
    if cmd == "audit-margin-topups" {
        return margin::topup::audit::cli(&path).await;
    }
    if cmd == "audit-isolated-margin" {
        return margin::audit::cli(&path).await;
    }
    if cmd == "audit-margin-conditions" {
        return spot_conditions::credit::audit::cli(&path).await;
    }
    if cmd == "audit-spot-lists" {
        return spot_conditions::lists::cli(&path).await;
    }
    if cmd == "audit-quote-market" {
        return trade::quote_market::cli(&path).await;
    }
    if cmd == "audit-spot-settlements" {
        return spot_deliveries::cli(&path).await;
    }
    if cmd == "audit-trade-fees" {
        return trade::commissions::audit::cli(&path).await;
    }
    if cmd == "audit-insurance" {
        return perp_insurance::audit::cli(&path).await;
    }
    if cmd == "audit-funding" {
        return funding_audit::cli(&path).await;
    }
    if cmd == "verify-btc-withdrawal" {
        let wid = std::env::args()
            .nth(2)
            .ok_or_else(|| bad("用法 verify-btc-withdrawal 提币编号"))?;
        return btc_monitor::replay(&path, &wid).await;
    }
    if cmd == "verify-sol-withdrawal" {
        let wid = std::env::args()
            .nth(2)
            .ok_or_else(|| bad("用法 verify-sol-withdrawal 提币编号"))?;
        return sol_monitor::replay(&path, &wid).await;
    }
    let (ownership, upgrade_format) = recovery::service_access(&path, &cmd).await?;
    let db = open_db(
        &path,
        sandbox,
        local_policy.as_ref(),
        btc_anchor.as_deref(),
        sol_genesis.as_deref(),
    )
    .await?;
    if cmd == "serve-sol-lab" {
        init_staff(&db, &path.with_file_name("SOL验证链工作台账户.txt")).await?;
    }
    if cmd == "serve-btc-regtest" {
        init_staff(&db, &path.with_file_name("BTC回归工作台账户.txt")).await?;
    }
    if sandbox {
        init_staff(&db, &path.with_file_name("联调工作台账户.txt")).await?;
    }
    if cmd == "serve-tron-lab" {
        init_staff(&db, &path.with_file_name("私链工作台账户.txt")).await?;
    }
    if cmd == "init-staff" {
        return init_staff(&db, &path.with_file_name("初始工作台账户.txt")).await;
    }
    if matches!(
        cmd.as_str(),
        "add-address" | "add-tron-lab-address" | "add-btc-regtest-address" | "add-sol-lab-address"
    ) {
        let mut args: Vec<_> = std::env::args().skip(2).collect();
        if sol_lab {
            args.insert(0, "SOL".into());
        }
        if btc_lab {
            args.insert(0, "BTC".into());
        }
        if tron_lab {
            args.insert(0, String::from("TRC20"));
        }
        ensure(
            args.len() == 2,
            "用法 add-address ERC20|TRC20|BTC|BSC|SOL 托管地址",
        )?;
        let a = if btc_lab {
            btc_wire::destination(&args[1], bitcoin::Network::Regtest)?.to_string()
        } else {
            chain::normalize(&args[0], &args[1])?
        };
        let mut tx = db.begin_with("BEGIN IMMEDIATE").await?;
        if args[0] == "SOL" {
            sol_payout::check_import(&mut tx, &a, &withdrawals::Config::sol_only()?).await?;
        }
        if args[0] == "BTC" {
            btc_payout::check_import(&mut tx, &a).await?;
        }
        if matches!(args[0].as_str(), "ERC20" | "BSC" | "TRC20") {
            let cfg = withdrawals::Config::load(false, tron_lab, btc_lab)?;
            tron_payout::check_import(&mut tx, &cfg, &args[0], &a).await?;
        }
        sqlx::query("INSERT INTO addresses(network,address) VALUES(?,?)")
            .bind(&args[0])
            .bind(a)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        println!("收款地址已加入待分配池");
        return Ok(());
    }
    ensure(
        matches!(
            cmd.as_str(),
            "serve"
                | "serve-lan"
                | "serve-c2c-sandbox"
                | "serve-tron-lab"
                | "serve-btc-regtest"
                | "serve-sol-lab"
        ),
        "未知命令",
    )?;
    // SQLite serializes writes. Queue them before taking a connection so that busy
    // writers cannot consume the WAL readers needed for quotes and account queries.
    let marker: i64 = sqlx::query_scalar("PRAGMA application_id")
        .fetch_one(&db)
        .await?;
    let signed_ledger =
        cmd == "serve" || ledger::original_marker(marker) == ledger::SIGNED_PLATFORM;
    let debug_mailbox =
        if !signed_ledger && (sandbox || tron_lab || btc_lab || sol_lab || cmd == "serve-lan") {
            Some(
                std::path::absolute(path.with_file_name("开发信箱"))
                    .map_err(|_| bad("无法定位开发信箱"))?,
            )
        } else {
            None
        };
    let writer = ledger_pool(1)
        .connect_with((*db.connect_options()).clone())
        .await?;
    let trade_reads = ledger_pool(4)
        .connect_with(
            (*db.connect_options())
                .clone()
                .create_if_missing(false)
                .pragma("query_only", "ON"),
        )
        .await?;
    let cursor_secret: Vec<u8> =
        sqlx::query_scalar("SELECT secret FROM market_cursor_key WHERE singleton=1")
            .fetch_one(&db)
            .await?;
    let (http, lan_http) = upstream_clients()?;
    let approval_seed: Vec<u8> =
        sqlx::query_scalar("SELECT seed FROM payout_approval_authority WHERE singleton=1")
            .fetch_one(&db)
            .await?;
    let mail = security_mail::Mail::load(debug_mailbox)?;
    let local_login = !signed_ledger
        && matches!(cmd.as_str(), "serve-lan" | "serve-c2c-sandbox")
        && mail.mode() == "local-mailbox";
    let cursor_key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &cursor_secret);
    let test_login_scope = local_login.then(|| {
        hex::encode(ring::hmac::sign(&cursor_key, b"local-login-form/ledger/v1").as_ref())
    });
    let mut app = App {
        sandbox_bitget: false,
        dual_http: None,
        wal: ledger_wal::Wal::start(&db),
        audits: audit_reads::Reports::open(&db).await?,
        trading_queue: trading_queue::Queue::configured()?,
        trade_reads,
        close_totals: moka::future::Cache::new(4096),
        fill_totals: moka::future::Cache::new(8192),
        payout_authority: std::sync::Arc::new(payout_evm::authority(&approval_seed)?),
        db,
        writer,
        http,
        lan_http,
        c2c_reference: c2c_floating::feed::Feed::new()?,
        reference_status: Default::default(),
        device_challenges: std::sync::Arc::new(auth::device_proof::Challenges::for_ledger(&path)?),
        android_hardware: std::sync::Arc::new(auth::android::Service::new(local_login)?),
        limits: Default::default(),
        mail: std::sync::Arc::new(mail),
        test_login_scope,
        device_signature_required: signed_ledger
            || !(local_login || sandbox || tron_lab || btc_lab || sol_lab),
        dummy_hash: auth::hash(id()).await?,
        tickers: Default::default(),
        candle_cache: Default::default(),
        alert_feeds: Default::default(),
        streams: Default::default(),
        account_streams: Default::default(),
        depth: Default::default(),
        position_values: position_pages::cache(),
        market_cursor_key: std::sync::Arc::new(cursor_key),
        authenticator_keys: std::sync::Arc::new(auth::authenticator::Keys::for_ledger(&path)),
        archive: Default::default(),
        sandbox,
        merchant_refund_hold_secs: std::env::var("EXCHANGE_C2C_BOND_HOLD_SECONDS").map_or_else(
            |e| {
                if e == std::env::VarError::NotPresent {
                    Ok(0)
                } else {
                    Err(bad("保证金保障期配置无效"))
                }
            },
            |s| {
                s.parse::<u32>()
                    .map_err(|_| bad("保证金保障期须为非负整数秒"))
            },
        )?,
        payout: std::sync::Arc::new(if sol_lab {
            withdrawals::Config::sol_only()?
        } else {
            withdrawals::Config::load(sandbox, tron_lab, btc_lab)?
        }),
        chains: if let Some(genesis) = sol_genesis {
            let mut c = chain::Config::disabled();
            c.native = native_nodes::Nodes::sol_lab(genesis)?;
            c
        } else if let Some(anchor) = btc_anchor {
            let mut c = chain::Config::disabled();
            c.native = native_nodes::Nodes::regtest(anchor)?;
            c
        } else if let Some(policy) = local_policy {
            chain::Config::local_tron(policy)?
        } else if sandbox {
            chain::Config::disabled()
        } else {
            chain::Config::load()
        },
    };
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let addr = if sol_lab {
        std::env::var("EXCHANGE_SOL_LAB_BIND").unwrap_or_else(|_| "127.0.0.1:9391".into())
    } else if btc_lab {
        std::env::var("EXCHANGE_BTC_REGTEST_BIND").unwrap_or_else(|_| "127.0.0.1:9389".into())
    } else if tron_lab {
        std::env::var("EXCHANGE_TRON_LAB_BIND").unwrap_or_else(|_| "127.0.0.1:9388".into())
    } else if sandbox {
        std::env::var("EXCHANGE_SANDBOX_BIND").unwrap_or_else(|_| "127.0.0.1:9387".into())
    } else if let Ok(bind) = std::env::var("EXCHANGE_BIND") {
        bind
    } else if cmd == "serve-lan" {
        let config = std::fs::read(root.join("前端/config/debug-server.json"))
            .map_err(|_| bad("无法读取顾客端内网调试配置"))?;
        let config: serde_json::Value =
            serde_json::from_slice(&config).map_err(|_| bad("内网调试配置格式错误"))?;
        let port = config["port"]
            .as_u64()
            .filter(|n| (1..=65535).contains(n))
            .ok_or_else(|| bad("内网调试端口无效"))?;
        format!("0.0.0.0:{port}")
    } else {
        "127.0.0.1:9386".into()
    };
    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .map_err(|_| bad("监听地址不可用"))?;
    sol_payout::register_custody(&app).await?;
    if upgrade_format {
        let mut tx = app.writer.begin_with("BEGIN IMMEDIATE").await?;
        if marker & ledger::SEPARATE_REFERENCES == 0 {
            sqlx::raw_sql(include_str!("../market_references.sql"))
                .execute(&mut *tx)
                .await?;
            // Existing alerts observed the spot reference. Preserve their operands, cursor and 24h basis.
            sqlx::query("UPDATE price_alerts SET source='venue-margin-mark' WHERE source='venue-mark' AND state='active'").execute(&mut *tx).await?;
            sqlx::query(
                "UPDATE alert_heads SET source='venue-margin-mark' WHERE source='venue-mark'",
            )
            .execute(&mut *tx)
            .await?;
        }
        if marker & ledger::AUTHENTICATORS == 0 {
            sqlx::raw_sql(include_str!("../authenticator.sql"))
                .execute(&mut *tx)
                .await?;
        }
        if marker & ledger::TRON_DEPOSIT_ANCHORS == 0 {
            sqlx::raw_sql(include_str!("../tron_deposit_anchors.sql"))
                .execute(&mut *tx)
                .await?;
        }
        if marker & ledger::MAIL_IDENTITY == 0 {
            sqlx::raw_sql(include_str!("../mail_identity.sql"))
                .execute(&mut *tx)
                .await?;
        }
        let next = ledger::CURRENT_FORMAT
            | if signed_ledger {
                ledger::SIGNED_PLATFORM
            } else {
                marker
            };
        sqlx::query(&format!("PRAGMA application_id={next}"))
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        // Keep the exclusive gate through first-time source binding below.
    }
    // The reference table is installed during format promotion above. A new
    // ledger and the init-staff CLI do not have it during the common migrations.
    sqlx::raw_sql(include_str!("../grid_sample.sql"))
        .execute(&app.writer)
        .await?;
    app.dual_http = trade::dual::configure(&app).await?;
    app.sandbox_bitget = trade::sandbox_perp::configure(&app).await?;
    if upgrade_format {
        let expected = ledger::CURRENT_FORMAT
            | if signed_ledger {
                ledger::SIGNED_PLATFORM
            } else {
                marker
            };
        recovery::share_promoted_writer(
            &ownership,
            &path,
            expected,
            trade::references::Feed::perpetual(&app),
        )?;
    }
    tokio::spawn(trade::clearing::worker(app.clone()));
    while trade::deadlines::tick(&app).await? > 0 {}
    tokio::spawn(trade::deadlines::worker(app.clone()));
    tokio::spawn(disconnect::worker(app.clone()));
    tokio::spawn(trade::commissions::bnb::worker(app.clone()));
    tokio::spawn(account_stream::monitor(app.clone()));
    tokio::spawn(convert::worker(app.clone()));
    tokio::spawn(earn::worker(app.clone()));
    tokio::spawn(grid::worker(app.clone()));
    tokio::spawn(twap::worker(app.clone()));
    tokio::spawn(xlan_drop::worker(app.clone()));
    tokio::spawn(launchpool::worker(app.clone()));
    for feed in [
        trade::references::Feed::Spot,
        trade::references::Feed::perpetual(&app),
    ] {
        let a = app.clone();
        tokio::spawn(async move {
            loop {
                feed.poll(&a).await;
                tokio::time::sleep(Duration::from_secs(10)).await;
            }
        });
    }
    tokio::spawn(margin_risk::worker(app.clone()));
    tokio::spawn(maintenance(app.clone()));
    tokio::spawn(perp_funding::worker(app.clone()));
    tokio::spawn(position_close_all::worker(app.clone()));
    tokio::spawn(position_close_all::targets::worker(app.clone()));
    tokio::spawn(c2c_ad_cleanup::worker(app.clone()));
    tokio::spawn(c2c_business::worker(app.clone()));
    tokio::spawn(c2c_floating::feed::worker(app.clone()));
    tokio::spawn(p2p::expire_worker(app.clone()));
    tokio::spawn(c2c_mail::worker(app.clone()));
    tokio::spawn(statements::worker(app.clone()));
    tokio::spawn(support::photos::worker(app.clone()));
    tokio::spawn(sol_monitor::worker(app.clone()));
    tokio::spawn(alert_monitor::run(app.clone(), false));
    tokio::spawn(alert_monitor::run(app.clone(), true));
    if !sandbox {
        tokio::spawn(payout_worker::worker(app.clone()));
        tokio::spawn(tron_monitor::worker(app.clone()));
        tokio::spawn(btc_monitor::worker(app.clone()));
        tokio::spawn(native_deposits::guard_worker(app.clone()));
        tokio::spawn(chain::tron_history_worker(app.clone()));
        for network in native_nodes::NETWORKS {
            tokio::spawn(native_scan::worker(app.clone(), network));
        }
        let a = app.clone();
        tokio::spawn(async move {
            loop {
                if let Err(e) = chain::scan(&a).await {
                    eprintln!("scan: {}", e.1)
                }
                tokio::time::sleep(Duration::from_secs(25)).await;
            }
        });
    }
    let reports = audit_reads::routes(&app);
    let service = Router::new()
        .route("/health", get(api::health))
        .route("/time", get(api::server_time))
        .route("/auth/device-key", post(auth::device_key))
        .route(
            "/auth/android-attestation/challenge",
            post(auth::android::challenge),
        )
        .route(
            "/auth/android-attestation/email",
            post(auth::android::email)
                .layer(DefaultBodyLimit::max(auth::android::MAX_ENROLLMENT_BODY)),
        )
        .route(
            "/auth/android-attestation/confirm",
            post(auth::android::confirm),
        )
        .route(
            "/auth/device-challenges",
            post(auth::device_proof::challenges),
        )
        .route("/auth/mail", get(auth::mail_status))
        .route(
            "/auth/mail-code/challenge",
            post(auth::mail_code::challenge),
        )
        .route("/auth/mail-code/confirm", post(auth::mail_code::confirm))
        .route("/auth/mail-code/receipt", post(auth::mail_code::receipt))
        .route("/auth/challenge", post(auth::challenge))
        .route("/staff/auth/request-limits", get(auth::admission::desk))
        .route("/auth/migrate", post(auth::migrate))
        .route("/auth/recover", post(auth::recover))
        .route("/auth/password", post(auth::change_password))
        .route("/auth/security", get(auth::security))
        .route(
            "/auth/authenticator/setup",
            post(auth::authenticator::setup),
        )
        .route(
            "/auth/authenticator/enable",
            post(auth::authenticator::enable),
        )
        .route(
            "/auth/authenticator/remove",
            post(auth::authenticator::remove),
        )
        .route(
            "/auth/authenticator/reset",
            post(auth::authenticator::reset),
        )
        .route(
            "/auth/authenticator/receipt",
            post(auth::authenticator::receipt),
        )
        .route("/auth/session", get(auth::session_status))
        .route("/auth/device-requests", get(auth::activity::requests))
        .route(
            "/auth/device-requests/{id}/decline",
            post(auth::activity::decline),
        )
        .route("/auth/device/forget", post(auth::forget_device))
        .route("/auth/protection/funds", get(auth::protection::funds))
        .route("/auth/protection/help", post(auth::protection::help::open))
        .route(
            "/auth/protection/help/messages",
            get(auth::protection::help::messages).post(auth::protection::help::post),
        )
        .route("/auth/protection", post(auth::protection::apply))
        .route("/auth/protection/receipt", post(auth::protection::receipt))
        .route(
            "/staff/account-protection",
            get(auth::protection::staff_history),
        )
        .route("/register", post(auth::register))
        .route("/login", post(auth::login))
        .route("/logout", post(auth::logout))
        .route("/me", get(api::me))
        .route("/notices", get(notices::page))
        .route("/notices/read", post(notices::read))
        .route("/notices/preference", post(notices::preference))
        .route("/account/stream", get(account_stream::connect))
        .route("/account/stream/authorize", post(account_stream::authorize))
        .route("/command", post(api::command))
        .route("/market", get(api::market))
        .route("/staff/perp-reference", get(trade::dual::review::status))
        .route(
            "/staff/perp-reference/check",
            post(trade::dual::review::check),
        )
        .route("/market/references", get(trade::dual::evidence))
        .route("/markets/tickers", get(candles::tickers::list))
        .route("/markets/trades", get(candles::tickers::trades))
        .route("/orders/limits", get(order_limits::personal))
        .route("/orders/limits/admin", get(order_limits::desk))
        .route("/market/risk-settlement", get(trade::clearing::detail))
        .route("/market/spot-peg", get(trade::spot_peg::preview))
        .route("/market/price-match", get(trade::price_match::preview))
        .route("/funding", get(funding_history::quote))
        .route("/funding/periods", get(funding_history::periods))
        .route("/funding/observations", get(funding_history::observations))
        .route("/funding/payments", get(funding_history::payments))
        .route("/funding/cover", get(funding_cover::status))
        .route("/funding/cover/history", get(funding_cover::history))
        .route("/funding/cover/preview", post(funding_cover::preview))
        .route("/funding/cover/resolve", post(funding_cover::resolve))
        .route("/klines", get(candles::history))
        .route("/price-alerts", get(price_alerts::list))
        .route("/price-alerts/quote", get(price_alerts::quote))
        .route("/price-alerts/events", get(price_alerts::events))
        .route("/price-alerts/event", get(price_alerts::event))
        .route("/depth", get(depth::snapshot))
        .route("/depth/stream", get(depth::connect))
        .route("/klines/stream", get(candle_stream::connect))
        .route("/klines/trades", get(candle_trades::history))
        .route("/klines/volume-profile", get(candle_trades::profile))
        .route(
            "/klines/mine",
            post(account_candles::markers).layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route("/klines/mine/trades", get(candle_trades::mine))
        .route(
            "/positions/close-all/{id}/fills",
            get(position_close_all::fills),
        )
        .route("/positions/risk", get(position_risk::snapshot))
        .route("/positions/adl", get(trade::adl::rank))
        .route("/positions/history", get(position_pages::history))
        .route("/positions/close-quote", post(position_pages::close_quote))
        .route("/orders/quote-market", post(trade::quote_market::preview))
        .route("/orders/balance-size", post(trade::balance_size::preview))
        .route("/positions/calculator", post(trade::calculator::preview))
        .route("/positions/exposure", post(portfolio::exposure::report))
        .route("/spot/settlements/receipt", get(spot_deliveries::receipt))
        .route("/spot/settlements/fills", get(spot_deliveries::fills))
        .route("/orders/iceberg", get(trade::iceberg::list))
        .route("/orders/scaled", get(scaled::list))
        .route("/orders/scaled/preview", post(scaled::preview))
        .route("/orders/scaled/detail", get(scaled::detail))
        .route("/orders/scaled/resolve", post(scaled::resolve))
        .route("/orders/grid", get(grid::list))
        .route("/orders/grid/preview", post(grid::preview))
        .route("/orders/grid/resolve", post(grid::resolve))
        .route("/orders/grid/events", get(grid::events))
        .route("/orders/twap", get(twap::list))
        .route("/orders/twap/events", get(twap::events))
        .route("/orders/twap/preview", post(twap::preview))
        .route("/orders/twap/resolve", post(twap::resolve))
        .route("/trading/cooling", get(cooling::history))
        .route("/trading/cooling/items", get(cooling::details))
        .route("/trading/cooling/preview", post(cooling::preview))
        .route("/trading/cooling/resolve", post(cooling::resolve))
        .route("/positions/pnl", get(futures_pnl::report))
        .route("/positions/pnl/entries", get(futures_pnl::entries))
        .route("/positions/settlements", get(perp_close::history))
        .route(
            "/positions/pnl-targets",
            get(position_close_all::targets::list),
        )
        .route(
            "/positions/pnl-targets/preview",
            post(position_close_all::targets::preview),
        )
        .route(
            "/positions/pnl-targets/resolve",
            post(position_close_all::targets::resolve),
        )
        .route("/positions/close-all/quote", get(position_close_all::quote))
        .route(
            "/positions/close-all/receipt",
            post(position_close_all::receipt),
        )
        .route("/positions/close-all", get(position_close_all::history))
        .route("/positions/close-all/{id}", get(position_close_all::detail))
        .route("/margin/history", get(margin::history))
        .route("/margin/limits", get(margin::limits::history))
        .route("/margin/interest", get(margin::interest::history))
        .route("/margin/interest/days", get(margin::days::history))
        .route(
            "/positions/reduce/groups",
            get(position_margin::reduce::groups),
        )
        .route("/positions/reduce", get(position_margin::reduce::history))
        .route(
            "/positions/reduce/preview",
            post(position_margin::reduce::preview),
        )
        .route(
            "/positions/reduce/resolve",
            post(position_margin::reduce::resolve),
        )
        .route(
            "/positions/reversals",
            get(position_margin::reverse::history),
        )
        .route(
            "/positions/reversals/preview",
            post(position_margin::reverse::preview),
        )
        .route(
            "/positions/reversals/resolve",
            post(position_margin::reverse::resolve),
        )
        .route("/wallets/transfers", get(margin::transfers::history))
        .route(
            "/wallets/transfers/preview",
            post(margin::transfers::preview),
        )
        .route(
            "/wallets/transfers/resolve",
            post(margin::transfers::resolve),
        )
        .route("/margin/repayments", get(margin::wallet_repay::history))
        .route(
            "/margin/repayments/preview",
            post(margin::wallet_repay::preview),
        )
        .route(
            "/margin/repayments/resolve",
            post(margin::wallet_repay::resolve),
        )
        .route("/margin/exits", get(margin::exit::history))
        .route("/margin/exits/preview", post(margin::exit::preview))
        .route("/margin/exits/resolve", post(margin::exit::resolve))
        .route("/margin/topups", get(margin::topup::history))
        .route("/margin/calls", get(margin::calls::history))
        .route("/margin/risk", get(margin::risk))
        .route("/positions/guard", get(position_margin::guard::quote))
        .route(
            "/positions/guard/history",
            get(position_margin::guard::history),
        )
        .route(
            "/positions/guard/settings",
            get(position_margin::guard::settings),
        )
        .route("/positions/margin", get(position_margin::quote))
        .route("/positions/margin/history", get(position_margin::history))
        .route("/positions/margin/receipt", post(position_margin::receipt))
        .route(
            "/positions/leverage/batches",
            get(position_margin::leverage::batches::history),
        )
        .route(
            "/positions/leverage/batches/lots",
            get(position_margin::leverage::batches::lots),
        )
        .route(
            "/positions/leverage/batches/preview",
            post(position_margin::leverage::batches::preview),
        )
        .route(
            "/positions/leverage/batches/resolve",
            post(position_margin::leverage::batches::resolve),
        )
        .route("/positions/leverage", get(position_margin::leverage::quote))
        .route(
            "/positions/leverage/history",
            get(position_margin::leverage::history),
        )
        .route(
            "/positions/leverage/receipt",
            post(position_margin::leverage::receipt),
        )
        .route(
            "/orders/amendments/receipt",
            post(order_amendments::receipt),
        )
        .route("/orders/amendments", get(order_amendments::history))
        .route("/spot/order-lists", get(spot_conditions::lists::history))
        .route(
            "/spot/order-lists/{id}/reductions",
            get(spot_conditions::lists::reductions::history),
        )
        .route("/spot/conditions", get(spot_conditions::history))
        .route(
            "/spot/conditions/{id}/reductions",
            get(spot_conditions::reductions::history),
        )
        .route("/spot/conditions/receipt", post(spot_conditions::receipt))
        .route("/orders/history", get(order_records::history))
        .route("/orders/executions", get(order_records::executions))
        .route("/orders/prevented-matches", get(trade::prevention::history))
        .route("/orders/disconnect", get(disconnect::list))
        .route("/orders/disconnect/preview", post(disconnect::preview))
        .route("/orders/disconnect/beat", post(disconnect::beat))
        .route("/orders/disconnect/resolve", post(disconnect::resolve))
        .route("/orders/disconnect/audit", get(disconnect::audit))
        .route("/orders/cancel-all", get(order_cancellations::history))
        .route("/orders/cancel-all/quote", post(order_cancellations::quote))
        .route(
            "/orders/cancel-all/receipt",
            post(order_cancellations::receipt),
        )
        .route("/orders/cancel-all/{id}", get(order_cancellations::detail))
        .route(
            "/orders/receipt",
            get(order_records::receipt).post(order_records::lookup),
        )
        .route(
            "/orders/requests/receipt",
            post(order_records::lookup_request),
        )
        .route("/orders/requests/abandon", post(order_records::abandon))
        .route("/orders/amendments/fills", get(order_amendments::fills))
        .route(
            "/positions/entry-exits",
            get(position_exits::entry::reports::history),
        )
        .route("/perp/conditions", get(perp_conditions::reports::history))
        .route(
            "/perp/conditions/rules",
            get(perp_conditions::reports::rules),
        )
        .route("/positions/exits", get(position_exits::history))
        .route("/positions/exits/receipt", post(position_exits::lookup))
        .route(
            "/positions/exits/resolve",
            post(position_exits::ladder::resolve),
        )
        .route("/positions/exits/fills", get(position_exits::fills))
        .route("/ads", get(api::ads))
        .route("/c2c/inbox", get(c2c_activity::inbox))
        .route("/c2c/inbox/{order}/read", post(c2c_activity::seen))
        .route("/c2c/orders", get(c2c_orders::history))
        .route("/c2c/release-queue", get(c2c_release_wait::platform))
        .route("/c2c/merchant/business", get(c2c_business::report))
        .route("/c2c/merchant/business/receipt", post(c2c_business::lookup))
        .route("/c2c/merchant/exits", get(merchant_exits::history))
        .route("/c2c/merchant/exits/receipt", post(merchant_exits::lookup))
        .route("/c2c/merchant/exits/{id}", get(merchant_exits::detail))
        .route("/c2c/orders/{id}", get(c2c_receipts::detail))
        .route(
            "/c2c/orders/{id}/cancel-quote",
            get(c2c_cancellations::quote),
        )
        .route("/c2c/operations/receipt", post(c2c_receipts::lookup))
        .route("/c2c/operations/abandon", post(c2c_receipts::abandon))
        .route("/c2c/releases/challenge", post(c2c_release::challenge))
        .route("/c2c/messages", get(c2c_orders::messages))
        .route("/c2c/reviews", get(c2c_reviews::list))
        .route("/c2c/reviews/{seq}", get(c2c_reviews::detail))
        .route("/c2c/fast", get(c2c_fast::reports::history))
        .route("/c2c/fast/challenge", post(c2c_fast::challenge))
        .route("/c2c/orders/{id}/fast", get(c2c_fast::quote))
        .route(
            "/c2c/reviews/{seq}/shortfall/history",
            get(c2c_shortfalls::history),
        )
        .route(
            "/c2c/reviews/{seq}/shortfall/payment",
            get(c2c_shortfalls::payment),
        )
        .route("/c2c/reviews/{seq}/refunds", get(c2c_refunds::history))
        .route(
            "/c2c/reviews/{seq}/evidence",
            post(c2c_evidence::upload).layer(DefaultBodyLimit::max(c2c_evidence::MAX_UPLOAD)),
        )
        .route("/c2c/reviews/{seq}/evidence/{id}", get(c2c_evidence::view))
        .route(
            "/c2c/feedback/profiles/{subject}",
            get(c2c_feedback::public),
        )
        .route("/c2c/feedback/orders/{id}", get(c2c_feedback::order))
        .route("/c2c/feedback/received", get(c2c_feedback::received))
        .route("/c2c/feedback/appeals", get(c2c_feedback::cases))
        .route(
            "/c2c/feedback/appeals/{case}/evidence",
            post(c2c_feedback::files::upload)
                .layer(DefaultBodyLimit::max(c2c_evidence::MAX_UPLOAD)),
        )
        .route(
            "/c2c/feedback/appeals/{case}/evidence/{file}",
            get(c2c_feedback::files::view),
        )
        .route("/c2c/market", get(c2c_market::browse))
        .route("/c2c/reference", get(c2c_floating::feed::reference))
        .route("/c2c/blocks", get(c2c_blocks::page))
        .route("/c2c/market/quote", post(c2c_offers::quote))
        .route("/c2c/payment-methods", get(c2c_payees::list))
        .route(
            "/c2c/payment-methods/challenge",
            post(c2c_payees::verification::challenge),
        )
        .route("/c2c/payment-methods/receipt", post(c2c_payees::receipt))
        .route("/c2c/payment-methods/{id}", get(c2c_payees::detail))
        .route("/c2c/payment-methods/{id}/qr", get(c2c_payees::qr::own))
        .route(
            "/c2c/payment-methods/scan/{rail}",
            post(c2c_payees::qr::scan).layer(DefaultBodyLimit::max(c2c_evidence::MAX_UPLOAD)),
        )
        .route(
            "/c2c/orders/{id}/payment-qr",
            get(c2c_payees::settlement::order_qr),
        )
        .route("/c2c/merchant/receipt", post(c2c_ad_history::receipt))
        .route("/c2c/merchant/ads", get(c2c_ad_history::catalog))
        .route("/c2c/merchant/ads/{ad}", get(c2c_ad_history::details))
        .route("/c2c/express/quote", post(c2c_express::quote))
        .route("/p2p/me", get(api::p2p_me))
        .route("/withdrawals", get(withdrawals::history))
        .route("/withdrawals/address-book", get(withdrawal_book::list))
        .route(
            "/withdrawals/address-book/history",
            get(withdrawal_book::history),
        )
        .route(
            "/withdrawals/address-book/challenge",
            post(withdrawal_book::challenge),
        )
        .route(
            "/withdrawals/address-book/confirm",
            post(withdrawal_book::confirm),
        )
        .route(
            "/withdrawals/address-book/receipt",
            post(withdrawal_book::receipt),
        )
        .route("/withdrawals/{id}", get(withdrawals::detail))
        .route("/invites", get(invite::page))
        .route("/invites/resolve", post(invite::resolve))
        .route("/fees/vip", get(trade::commissions::vip::page))
        .route("/fees/vip/level", get(trade::commissions::vip::level))
        .route("/fees/costs", get(trade::commissions::costs::report))
        .route("/fees/xlan", get(trade::commissions::xlan::customer))
        .route(
            "/fees/xlan/preview",
            post(trade::commissions::xlan::preview),
        )
        .route("/fees/xlan/admin", get(trade::commissions::xlan::admin))
        .route("/fees/bnb", get(trade::commissions::bnb::customer))
        .route(
            "/fees/bnb/futures/receipt",
            get(trade::commissions::bnb_receipt::read),
        )
        .route(
            "/fees/bnb/futures/fills",
            get(trade::commissions::bnb_receipt::case_fills),
        )
        .route("/fees/entries", get(trade::commissions::entries))
        .route("/fees/admin", get(trade::commissions::desk))
        .route("/insurance/fund", get(perp_insurance::fund))
        .route("/positions/liquidations", get(perp_insurance::history))
        .route("/withdrawals/staff", get(withdrawals::staff))
        .route("/withdrawals/sol-custody", get(sol_payout::custody))
        .route("/withdrawals/challenge", post(withdrawals::challenge))
        .route("/withdrawals/{id}/confirm", post(withdrawals::confirm))
        .route("/withdrawals/{id}/decision", post(withdrawals::decision))
        .route("/withdrawals/{id}/prepare", post(payout_worker::prepare))
        .route("/withdrawals/{id}/intent", get(payout_worker::package))
        .route("/withdrawals/{id}/signed", post(payout_worker::attach))
        .route("/deposits/native", get(native_deposits::history))
        .route("/deposits/history", get(native_deposits::asset_history))
        .route("/deposits/address-qr", get(native_deposits::address_qr))
        .route("/deposits/verify", post(api::deposit))
        .route("/tickets", get(api::threads))
        .route("/tickets/inbox", get(support::inbox_page))
        .route("/tickets/quality", get(support::quality::desk))
        .route("/tickets/records", get(support::records))
        .route("/tickets/submission", post(support::submission))
        .route("/tickets/receipt", post(support::receipts::preview))
        .route("/tickets/{id}/read", post(support::seen))
        .route("/tickets/{id}/messages", get(api::messages))
        .route(
            "/tickets/{id}/images",
            post(support::photos::upload).layer(DefaultBodyLimit::max(c2c_evidence::MAX_UPLOAD)),
        )
        .route(
            "/tickets/{id}/images/resolve",
            post(support::photos::resolve),
        )
        .route("/tickets/{id}/images/{seq}", get(support::photos::view))
        .route("/convert/small", get(convert::small::options))
        .route("/convert/small/quote", post(convert::small::quote))
        .route("/convert/small/history", get(convert::small::records))
        .route("/convert/quote", post(convert::quote))
        .route("/convert/plans", get(convert::history::plans))
        .route("/convert/history", get(convert::history::events))
        .route("/convert/fills/{id}", get(convert::history::receipt))
        .route("/convert/requests/receipt", post(convert::history::lookup))
        .route("/convert/requests/abandon", post(convert::history::abandon))
        .route("/staff/convert/inventory", get(convert::history::inventory))
        .route("/wallets/history", get(ledger::mine))
        .route("/wallets/portfolio", get(portfolio::overview))
        .route("/wallets/spot-basis", get(portfolio::basis::report))
        .route("/wallets/balance-days", get(portfolio::days::series))
        .route(
            "/wallets/balance-days/entries",
            get(portfolio::days::entries),
        )
        .route("/wallets/reserves", get(portfolio::reserves))
        .route("/launchpool", get(launchpool::pools))
        .route("/launchpool/events", get(launchpool::history))
        .route("/launchpool/preview", post(launchpool::preview))
        .route("/launchpool/resolve", post(launchpool::resolve))
        .route("/xlan/drops", get(xlan_drop::campaigns))
        .route("/xlan/drops/preview", post(xlan_drop::preview))
        .route("/xlan/drops/receipts", get(xlan_drop::receipts))
        .route("/xlan/drops/basis", get(xlan_drop::basis))
        .route("/xlan/drops/resolve", post(xlan_drop::resolve))
        .route("/earn", get(earn::overview))
        .route("/earn/history", get(earn::events))
        .route("/earn/auto", get(earn::reinvest::history))
        .route("/earn/requests/resolve", post(earn::resolve))
        .route("/wallets/outbound", get(outbound::list))
        .route("/wallets/outbound/usage", get(outbound::usage))
        .route("/wallets/outbound/challenge", post(outbound::challenge))
        .route("/wallets/outbound/confirm", post(outbound::confirm))
        .route("/wallets/outbound/resolve", post(outbound::resolve))
        .route("/wallets/pay", get(wallet_pay::mine))
        .route("/wallets/pay/qr", get(wallet_pay::picture))
        .route(
            "/wallets/pay/scan",
            post(c2c_payees::qr::scan_wallet)
                .layer(DefaultBodyLimit::max(c2c_evidence::MAX_UPLOAD)),
        )
        .route(
            "/wallets/pay/refund/preview",
            post(wallet_pay::refund::preview),
        )
        .route(
            "/wallets/pay/refund/challenge",
            post(wallet_pay::refund::challenge),
        )
        .route(
            "/wallets/pay/refund/confirm",
            post(wallet_pay::refund::confirm),
        )
        .route(
            "/wallets/pay/refund/resolve",
            post(wallet_pay::refund::resolve),
        )
        .route("/wallets/pay/preview", post(wallet_pay::preview))
        .route("/wallets/pay/challenge", post(wallet_pay::challenge))
        .route("/wallets/pay/confirm", post(wallet_pay::confirm))
        .route("/wallets/pay/receipt", post(wallet_pay::receipt))
        .route("/staff/wallets/pay", get(wallet_pay::admin))
        .route(
            "/statements",
            get(statements::history).post(statements::create),
        )
        .route("/statements/{id}/file", get(statements::download))
        .route(
            "/staff/accounts/{owner}/statements",
            get(statements::staff_history),
        )
        .route("/staff/ledger/history", get(ledger::history))
        .route("/staff/deposits/tron-review", get(chain::tron_review_page))
        .route("/staff/{section}", get(api::staff))
        .layer(DefaultBodyLimit::max(32768))
        .with_state(app.clone())
        .merge(reports)
        .layer(middleware::from_fn_with_state(
            app,
            auth::device_proof::authorize,
        ));
    let router = Router::new()
        .nest("/api", service)
        .nest_service("/staff", ServeDir::new(root.join("客服管理端")))
        .nest_service(
            "/shared/security",
            ServeDir::new(root.join("shared/security")),
        );
    let release = ServeDir::new(root.join("前端/dist/build/h5"));
    let router = if local_login {
        router.fallback_service(ServeDir::new(root.join("前端/dist/lan/h5")).fallback(release))
    } else {
        router.fallback_service(release)
    };
    let router = router.layer(middleware::from_fn(
        |req: Request<Body>, next: middleware::Next| async move {
            let api = req.uri().path().starts_with("/api/");
            let mut r = next.run(req).await;
            let h = r.headers_mut();
            h.insert(
                "x-content-type-options",
                HeaderValue::from_static("nosniff"),
            );
            h.insert("referrer-policy", HeaderValue::from_static("same-origin"));
            h.insert("x-frame-options", HeaderValue::from_static("SAMEORIGIN"));
            if api {
                h.insert("cache-control", HeaderValue::from_static("no-store"));
            }
            r
        },
    ));
    println!(
        "平台服务 http://{}  工作台 /staff/",
        listener.local_addr().unwrap()
    );
    axum::serve(
        listener,
        router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    .map_err(|_| bad("HTTP 服务中断"))
}
#[tokio::main]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("{}", e.1);
        std::process::exit(1)
    }
}
