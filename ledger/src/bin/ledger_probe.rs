//! Synthetic live integrity probe for the spot ledger and the order BFF.
//!
//! Every interval it:
//!
//! 1. Places a tiny far-from-market limit order through the BFF with
//!    `wait_ms: 0`. The BFF commits the durable ledger intent and must return
//!    `202 Accepted` with a status URL. The probe polls that URL until the
//!    order is open and cancels it.
//! 2. Reads the ledger console snapshot and sums every account row per asset
//!    (the UI rows plus the internal external/clearing rows). The double-entry
//!    invariant is `Σ user + clearing = 0` for every asset.
//!
//! Results are exposed as Prometheus gauges on `--listen`; Prometheus alerts
//! on a failed handoff, a nonzero asset total, or a stale probe.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::SystemTime;
use std::time::UNIX_EPOCH;

use anyhow::Context;
use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::response::Response;
use axum::routing::get;
use clap::Parser;
use matchengine_raft::order_book::Fixed;
use serde_json::Value;
use serde_json::json;
use tokio::net::TcpListener;

#[derive(Parser, Debug)]
#[command(about = "Live spot-ledger 202-handoff and zero-sum integrity probe")]
struct Opt {
    /// Order BFF base URL.
    #[arg(
        long,
        default_value = "http://orders.match-eu-1.svc.cluster.local:24300"
    )]
    bff_url: String,
    /// Ledger console base URL (the status listener).
    #[arg(
        long,
        default_value = "http://ledger-ha-console.match-eu-1.svc.cluster.local:7102"
    )]
    ledger_console_url: String,
    /// BFF target name.
    #[arg(long, default_value = "eurusd")]
    target: String,
    /// User that places the probe order. It must already have quote funds.
    #[arg(long, default_value_t = 1)]
    user: u64,
    /// Far-from-market buy price (must match the target tick).
    #[arg(long, default_value = "0.50000")]
    price: String,
    /// Base volume (must match the target lot).
    #[arg(long, default_value = "0.01")]
    volume: String,
    /// Seconds between probe cycles.
    #[arg(long, default_value_t = 60)]
    interval_secs: u64,
    /// Per-request HTTP timeout.
    #[arg(long, default_value_t = 10_000)]
    timeout_ms: u64,
    /// Prometheus/health listener.
    #[arg(long, default_value = "0.0.0.0:9100")]
    listen: SocketAddr,
    /// Run one cycle, print JSON and exit nonzero on failure.
    #[arg(long)]
    once: bool,
}

#[derive(Debug, Clone)]
struct ProbeState {
    handoff_ok: bool,
    handoff_latency_ms: u128,
    zero_sum_ok: bool,
    last_run_unix: u64,
    runs: u64,
    errors: u64,
    assets: BTreeMap<u32, Fixed>,
    last_error: String,
}

impl Default for ProbeState {
    fn default() -> Self {
        Self {
            handoff_ok: false,
            handoff_latency_ms: 0,
            zero_sum_ok: false,
            last_run_unix: 0,
            runs: 0,
            errors: 0,
            assets: BTreeMap::new(),
            last_error: "probe has not run yet".to_string(),
        }
    }
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    let opt = Opt::parse();
    anyhow::ensure!(opt.interval_secs > 0, "--interval-secs must be positive");
    anyhow::ensure!(opt.timeout_ms > 0, "--timeout-ms must be positive");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(opt.timeout_ms))
        .build()
        .context("build probe HTTP client")?;
    let state = Arc::new(Mutex::new(ProbeState::default()));

    if opt.once {
        run_cycle(&client, &opt, &state).await;
        let snapshot = state.lock().expect("probe state").clone();
        println!("{}", serde_json::to_string_pretty(&summary(&snapshot))?);
        if snapshot.handoff_ok && snapshot.zero_sum_ok {
            return Ok(());
        }
        std::process::exit(1);
    }

    let listener = TcpListener::bind(opt.listen)
        .await
        .with_context(|| format!("bind probe listener {}", opt.listen))?;
    let app = Router::new()
        .route("/health", get(health))
        .route("/live", get(live))
        .route("/metrics", get(metrics))
        .with_state(state.clone());
    let server = tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, app).await {
            tracing::error!(%error, "ledger probe listener stopped");
        }
    });

    run_cycle(&client, &opt, &state).await;
    let mut ticker = tokio::time::interval(Duration::from_secs(opt.interval_secs));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    ticker.tick().await;
    loop {
        tokio::select! {
            _ = ticker.tick() => run_cycle(&client, &opt, &state).await,
            _ = shutdown_signal() => break,
        }
    }
    server.abort();
    Ok(())
}

async fn run_cycle(client: &reqwest::Client, opt: &Opt, state: &Arc<Mutex<ProbeState>>) {
    let (handoff, latency_ms) = match handoff_probe(client, opt).await {
        Ok(latency) => (true, latency.as_millis()),
        Err(error) => {
            tracing::warn!(%error, "202 handoff probe failed");
            (false, 0)
        }
    };
    let (zero_sum, assets, balance_error) = match zero_sum_probe(client, opt).await {
        Ok(assets) => (
            assets.values().all(|total| *total == Fixed::ZERO),
            assets,
            None,
        ),
        Err(error) => {
            tracing::warn!(%error, "zero-sum probe failed");
            (false, BTreeMap::new(), Some(error))
        }
    };
    let now = now_unix();
    let mut state = state.lock().expect("probe state");
    state.runs = state.runs.saturating_add(1);
    state.handoff_ok = handoff;
    state.handoff_latency_ms = latency_ms;
    state.zero_sum_ok = zero_sum;
    state.assets = assets;
    state.last_run_unix = now;
    if handoff && zero_sum {
        state.last_error.clear();
    } else {
        state.errors = state.errors.saturating_add(1);
        state.last_error = balance_error.unwrap_or_else(|| {
            if handoff {
                "zero-sum invariant failed".to_string()
            } else {
                "202 handoff probe failed".to_string()
            }
        });
    }
    tracing::info!(handoff, zero_sum, latency_ms, "ledger probe cycle");
}

async fn handoff_probe(client: &reqwest::Client, opt: &Opt) -> Result<Duration, String> {
    let started = std::time::Instant::now();
    let client_order_id = format!("ledger-probe-{}", now_unix_nanos());
    let body = json!({
        "target": opt.target,
        "side": "Buy",
        "user_id": opt.user,
        "type": "Limit",
        "tif": "GTC",
        "volume": opt.volume,
        "volume_unit": "base",
        "post_only": false,
        "price": opt.price,
        "maker_fee_rate": "0",
        "taker_fee_rate": "0",
        "wait_ms": 0,
        "client_order_id": client_order_id,
    });
    let response = client
        .post(format!("{}/demo/api/orders", trim_url(&opt.bff_url)))
        .header("X-Demo-Action", "submit")
        .json(&body)
        .send()
        .await
        .map_err(|error| format!("place request: {error}"))?;
    let status = response.status();
    if status != StatusCode::ACCEPTED {
        let text = response.text().await.unwrap_or_default();
        return Err(format!(
            "place returned {status}, expected 202: {}",
            truncate(&text)
        ));
    }
    let location = response
        .headers()
        .get("Location")
        .and_then(|value| value.to_str().ok())
        .map(ToOwned::to_owned);
    let value: Value = response
        .json()
        .await
        .map_err(|error| format!("decode 202 body: {error}"))?;
    let status_url = value
        .get("status_url")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or(location)
        .ok_or_else(|| "202 response has no status_url/Location".to_string())?;
    let status_url = absolute_url(&opt.bff_url, &status_url);
    let latency = started.elapsed();

    let mut sequence = None;
    let mut state = String::new();
    for _ in 0..(opt.timeout_ms / 50).max(1) {
        let value = get_json(client, &status_url).await?;
        state = value
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        sequence = value.get("engine_sequence").and_then(Value::as_u64);
        if sequence.is_some() && matches!(state.as_str(), "open" | "partially_filled" | "filled") {
            break;
        }
        if matches!(
            state.as_str(),
            "rejected" | "cancelled" | "expired" | "unknown"
        ) {
            return Err(format!("probe order became {state}"));
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let sequence = sequence.ok_or_else(|| {
        format!(
            "probe intent was not bound within {}ms (state={state})",
            opt.timeout_ms
        )
    })?;

    if state != "filled" {
        let cancel = json!({
            "user_id": opt.user,
            "target": opt.target,
            "side": "Buy",
            "price": opt.price,
            "sequence": sequence,
        });
        let cancel_status = client
            .post(format!("{}/demo/api/orders/cancel", trim_url(&opt.bff_url)))
            .header("X-Demo-Action", "submit")
            .json(&cancel)
            .send()
            .await
            .map_err(|error| format!("cancel request: {error}"))?;
        if !cancel_status.status().is_success() {
            let text = cancel_status.text().await.unwrap_or_default();
            return Err(format!("cancel returned a failure: {}", truncate(&text)));
        }
        let mut final_state = String::new();
        for _ in 0..(opt.timeout_ms / 50).max(1) {
            let value = get_json(client, &status_url).await?;
            final_state = value
                .get("state")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            if matches!(final_state.as_str(), "cancelled" | "filled" | "expired") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if !matches!(final_state.as_str(), "cancelled" | "filled" | "expired") {
            return Err(format!(
                "probe cancel did not become terminal (state={final_state})"
            ));
        }
    }
    Ok(latency)
}

async fn zero_sum_probe(
    client: &reqwest::Client,
    opt: &Opt,
) -> Result<BTreeMap<u32, Fixed>, String> {
    let value = get_json(
        client,
        &format!("{}/console/api/ledger", trim_url(&opt.ledger_console_url)),
    )
    .await?;
    let accounts = value
        .get("accounts")
        .and_then(Value::as_array)
        .ok_or_else(|| "ledger snapshot has no accounts".to_string())?;
    let internal = value
        .get("internalAccounts")
        .and_then(Value::as_array)
        .ok_or_else(|| "ledger snapshot has no internalAccounts".to_string())?;
    let row_limit = value.get("rowLimit").and_then(Value::as_u64).unwrap_or(0);
    sum_accounts(accounts, internal, row_limit)
}

fn sum_accounts(
    accounts: &[Value],
    internal: &[Value],
    row_limit: u64,
) -> Result<BTreeMap<u32, Fixed>, String> {
    if row_limit > 0 && (accounts.len() as u64 >= row_limit || internal.len() as u64 >= row_limit) {
        return Err(format!(
            "console row limit {row_limit} reached; cannot prove the full zero-sum invariant"
        ));
    }
    let mut totals: BTreeMap<u32, Fixed> = BTreeMap::new();
    for row in accounts.iter().chain(internal) {
        let asset = row
            .get("asset")
            .and_then(Value::as_u64)
            .and_then(|asset| u32::try_from(asset).ok())
            .ok_or_else(|| format!("invalid account row: {row}"))?;
        let amount = row
            .get("amount")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("account row has no amount: {row}"))?
            .parse::<Fixed>()
            .map_err(|error| format!("parse amount: {error}"))?;
        let total = totals.entry(asset).or_insert(Fixed::ZERO);
        *total += amount;
    }
    Ok(totals)
}

async fn get_json(client: &reqwest::Client, url: &str) -> Result<Value, String> {
    let response = client
        .get(url)
        .send()
        .await
        .map_err(|error| format!("GET {url}: {error}"))?;
    let status = response.status();
    let text = response
        .text()
        .await
        .map_err(|error| format!("read {url}: {error}"))?;
    if !status.is_success() {
        return Err(format!("GET {url} returned {status}: {}", truncate(&text)));
    }
    serde_json::from_str(&text).map_err(|error| format!("decode {url}: {error}"))
}

fn summary(state: &ProbeState) -> Value {
    json!({
        "handoffOk": state.handoff_ok,
        "handoffLatencyMs": state.handoff_latency_ms,
        "zeroSumOk": state.zero_sum_ok,
        "runs": state.runs,
        "errors": state.errors,
        "assets": state.assets.iter().map(|(asset, total)| (asset.to_string(), total.to_string())).collect::<BTreeMap<_, _>>(),
        "error": state.last_error,
    })
}

async fn health(State(state): State<Arc<Mutex<ProbeState>>>) -> Response {
    let state = state.lock().expect("probe state");
    if state.last_run_unix > 0 && state.handoff_ok && state.zero_sum_ok {
        (StatusCode::OK, "ok\n").into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("{}\n", state.last_error),
        )
            .into_response()
    }
}

async fn live() -> Response {
    (StatusCode::OK, "ok\n").into_response()
}

async fn metrics(State(state): State<Arc<Mutex<ProbeState>>>) -> Response {
    let state = state.lock().expect("probe state");
    let mut text = String::with_capacity(1024);
    let _ = writeln!(
        text,
        "ledger_probe_handoff_ok {}",
        u8::from(state.handoff_ok)
    );
    let _ = writeln!(
        text,
        "ledger_probe_handoff_latency_ms {}",
        state.handoff_latency_ms
    );
    let _ = writeln!(
        text,
        "ledger_probe_zero_sum_ok {}",
        u8::from(state.zero_sum_ok)
    );
    let _ = writeln!(
        text,
        "ledger_probe_last_run_timestamp_seconds {}",
        state.last_run_unix
    );
    let _ = writeln!(text, "ledger_probe_runs_total {}", state.runs);
    let _ = writeln!(text, "ledger_probe_errors_total {}", state.errors);
    for (asset, total) in &state.assets {
        let imbalance = if *total < Fixed::ZERO {
            Fixed::ZERO - *total
        } else {
            *total
        };
        let _ = writeln!(
            text,
            "ledger_probe_asset_imbalance{{asset=\"{asset}\"}} {imbalance}"
        );
    }
    (StatusCode::OK, text).into_response()
}

fn trim_url(url: &str) -> &str {
    url.trim_end_matches('/')
}

fn absolute_url(base: &str, path: &str) -> String {
    if path.starts_with("http://") || path.starts_with("https://") {
        path.to_string()
    } else {
        format!("{}{}", trim_url(base), path)
    }
}

fn truncate(text: &str) -> String {
    text.chars().take(300).collect()
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn now_unix_nanos() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::SignalKind;
        use tokio::signal::unix::signal;

        if let Ok(mut terminate) = signal(SignalKind::terminate()) {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = terminate.recv() => {}
            }
            return;
        }
    }
    let _ = tokio::signal::ctrl_c().await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(asset: u32, amount: &str) -> Value {
        json!({"owner": "user", "asset": asset, "bucket": "available", "amount": amount})
    }

    #[test]
    fn zero_sum_sums_user_and_internal_rows_per_asset() {
        let accounts = vec![row(1, "10"), row(1, "-4"), row(2, "5")];
        let internal = vec![row(1, "-6"), row(2, "-5")];
        let totals = sum_accounts(&accounts, &internal, 0).unwrap();
        assert_eq!(totals.get(&1), Some(&Fixed::ZERO));
        assert_eq!(totals.get(&2), Some(&Fixed::ZERO));

        let broken = vec![row(1, "10")];
        let totals = sum_accounts(&broken, &[], 0).unwrap();
        assert_eq!(totals.get(&1), Some(&Fixed::from_units(10)));
    }

    #[test]
    fn zero_sum_rejects_a_truncated_console_snapshot() {
        let accounts = vec![row(1, "1"); 200];
        let error = sum_accounts(&accounts, &[], 200).unwrap_err();
        assert!(error.contains("row limit"), "{error}");
    }

    #[test]
    fn urls_join_relative_status_links() {
        assert_eq!(
            absolute_url("http://bff/", "/demo/api/orders/1?target=eurusd"),
            "http://bff/demo/api/orders/1?target=eurusd"
        );
        assert_eq!(
            absolute_url("http://bff", "http://other/x"),
            "http://other/x"
        );
    }
}
