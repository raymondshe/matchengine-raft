//! Supervisor for the stateless options risk/expiry workers.
//!
//! One pod runs one supervisor process and one long-lived child per contract.
//! The child list is rendered into a ConfigMap; adding/removing a contract
//! starts/stops one child without changing the pod template. The supervisor
//! restarts failed children with bounded backoff and exposes `/health`,
//! `/ready` and `/processes` for Kubernetes probes and diagnostics.

use std::collections::{BTreeMap, BTreeSet};
use std::process::Stdio;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use clap::Parser;
use serde::{Deserialize, Serialize};
use tokio::process::{Child, Command};
use tokio::sync::Mutex;
use tracing::{info, warn};

#[derive(Debug, Parser)]
#[command(
    name = "options-worker-supervisor",
    about = "Supervisor for options risk/expiry worker children"
)]
struct Opt {
    /// Rendered worker list (mounted from the options ConfigMap).
    #[arg(long, default_value = "/etc/options/workers.json")]
    config: std::path::PathBuf,
    /// Worker binary to run, e.g. /usr/local/bin/options-risk.
    #[arg(long)]
    binary: std::path::PathBuf,
    /// HTTP listen address for health/readiness/diagnostics.
    #[arg(long, default_value = "0.0.0.0:9090")]
    supervisor_addr: String,
    /// Maximum number of children started from the rendered list.
    #[arg(long, default_value_t = 256)]
    max_processes: usize,
    /// How often the rendered worker list is re-read.
    #[arg(long, default_value_t = 1_000)]
    poll_interval_ms: u64,
    /// Initial restart delay after a child exits.
    #[arg(long, default_value_t = 1_000)]
    restart_base_ms: u64,
    /// Maximum restart delay.
    #[arg(long, default_value_t = 30_000)]
    restart_max_ms: u64,
    /// How long a child must stay up before its backoff resets.
    #[arg(long, default_value_t = 60_000)]
    restart_stable_ms: u64,
    /// Readiness grace after a child starts.
    #[arg(long, default_value_t = 1_000)]
    ready_grace_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct WorkerSpec {
    name: String,
    #[serde(default)]
    args: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct WorkerConfig {
    #[serde(default)]
    workers: Vec<WorkerSpec>,
}

struct Managed {
    spec: WorkerSpec,
    child: Child,
    started: Instant,
    restarts: u32,
}

#[derive(Debug, Clone, Copy)]
struct Failure {
    failures: u32,
    next_attempt: Instant,
}

#[derive(Default)]
struct SupervisorState {
    desired: Vec<WorkerSpec>,
    running: BTreeMap<String, Managed>,
    rejected: Vec<Rejected>,
    failures: BTreeMap<String, Failure>,
    config_error: Option<String>,
    started: Option<Instant>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Rejected {
    name: String,
    reason: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct RunningView {
    name: String,
    args: Vec<String>,
    pid: u32,
    uptime_secs: u64,
    restarts: u32,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct StatusView {
    desired: Vec<WorkerSpec>,
    running: Vec<RunningView>,
    rejected: Vec<Rejected>,
    config_error: Option<String>,
    supervisor_uptime_secs: u64,
}

impl SupervisorState {
    fn status(&self) -> StatusView {
        StatusView {
            desired: self.desired.clone(),
            running: self
                .running
                .values()
                .map(|managed| RunningView {
                    name: managed.spec.name.clone(),
                    args: managed.spec.args.clone(),
                    pid: managed.child.id().unwrap_or_default(),
                    uptime_secs: managed.started.elapsed().as_secs(),
                    restarts: managed.restarts,
                })
                .collect(),
            rejected: self.rejected.clone(),
            config_error: self.config_error.clone(),
            supervisor_uptime_secs: self
                .started
                .map_or(0, |started| started.elapsed().as_secs()),
        }
    }
}

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
    let opt = Opt::parse();
    let state = Arc::new(Mutex::new(SupervisorState {
        started: Some(Instant::now()),
        ..Default::default()
    }));
    let app = Router::new()
        .route("/health", get(health))
        .route("/ready", get(ready))
        .route("/processes", get(processes))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind(&opt.supervisor_addr)
        .await
        .with_context(|| format!("bind supervisor {}", opt.supervisor_addr))?;
    let server = tokio::spawn(async move {
        if let Err(error) = axum::serve(listener, app).await {
            warn!(%error, "supervisor HTTP server stopped");
        }
    });

    let interval = Duration::from_millis(opt.poll_interval_ms.max(100));
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = matchengine_options_ledger::shutdown_signal() => break,
            _ = ticker.tick() => {
                reconcile(&opt, &state).await;
            }
        }
    }

    stop_all(&state).await;
    server.abort();
    Ok(())
}

async fn health(State(state): State<Arc<Mutex<SupervisorState>>>) -> impl IntoResponse {
    let state = state.lock().await;
    let status = state.status();
    (
        StatusCode::OK,
        Json(serde_json::json!({
            "status": "ok",
            "desired": status.desired.len(),
            "running": status.running.len(),
        })),
    )
}

async fn ready(State(state): State<Arc<Mutex<SupervisorState>>>) -> impl IntoResponse {
    let state = state.lock().await;
    let status = state.status();
    let mut failures = Vec::new();
    if let Some(error) = &status.config_error {
        failures.push(format!("config: {error}"));
    }
    for rejected in &status.rejected {
        failures.push(format!("{}: {}", rejected.name, rejected.reason));
    }
    for spec in &status.desired {
        if !status.running.iter().any(|row| row.name == spec.name) {
            failures.push(format!("{} is not running", spec.name));
        }
    }
    if failures.is_empty() {
        (
            StatusCode::OK,
            Json(serde_json::json!({
                "ready": true,
                "desired": status.desired.len(),
                "running": status.running.len(),
            })),
        )
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({
                "ready": false,
                "desired": status.desired.len(),
                "running": status.running.len(),
                "failures": failures,
            })),
        )
    }
}

async fn processes(State(state): State<Arc<Mutex<SupervisorState>>>) -> impl IntoResponse {
    let state = state.lock().await;
    (StatusCode::OK, Json(state.status()))
}

async fn reconcile(opt: &Opt, state: &Arc<Mutex<SupervisorState>>) {
    let config = match tokio::fs::read_to_string(&opt.config).await {
        Ok(text) => match serde_json::from_str::<WorkerConfig>(&text) {
            Ok(config) => Some(config),
            Err(error) => {
                warn!(path = %opt.config.display(), %error, "worker config parse failed");
                None
            }
        },
        Err(error) => {
            warn!(path = %opt.config.display(), %error, "worker config read failed");
            None
        }
    };

    let mut state = state.lock().await;
    if let Some(config) = config {
        let mut desired = Vec::with_capacity(config.workers.len());
        let mut names = BTreeSet::new();
        let mut rejected = Vec::new();
        for spec in config.workers {
            if spec.name.trim().is_empty() {
                rejected.push(Rejected {
                    name: spec.name,
                    reason: "empty worker name".to_string(),
                });
                continue;
            }
            if !names.insert(spec.name.clone()) {
                rejected.push(Rejected {
                    name: spec.name,
                    reason: "duplicate worker name".to_string(),
                });
                continue;
            }
            desired.push(spec);
        }
        for spec in desired.iter().skip(opt.max_processes) {
            rejected.push(Rejected {
                name: spec.name.clone(),
                reason: format!("max_processes {} exceeded", opt.max_processes),
            });
        }
        desired.truncate(opt.max_processes);
        state.desired = desired;
        state.rejected = rejected;
        state.config_error = None;
    } else {
        state.config_error = Some("worker config is unavailable or invalid".to_string());
    }

    reap_exited(&mut state, opt).await;
    stop_removed(&mut state).await;
    start_missing(&mut state, opt).await;
}

async fn reap_exited(state: &mut SupervisorState, opt: &Opt) {
    let mut exited = Vec::new();
    for (name, managed) in &mut state.running {
        match managed.child.try_wait() {
            Ok(Some(status)) => {
                exited.push((
                    name.clone(),
                    managed.started.elapsed(),
                    managed.restarts,
                    status,
                ));
            }
            Ok(None) => {}
            Err(error) => {
                warn!(worker = %name, %error, "worker try_wait failed");
            }
        }
    }
    for (name, elapsed, restarts, status) in exited {
        state.running.remove(&name);
        let failures = if elapsed >= Duration::from_millis(opt.restart_stable_ms) {
            0
        } else {
            state
                .failures
                .get(&name)
                .map_or(1, |failure| failure.failures.saturating_add(1))
        };
        let delay = restart_delay(opt, failures);
        state.failures.insert(
            name.clone(),
            Failure {
                failures,
                next_attempt: Instant::now() + delay,
            },
        );
        warn!(
            worker = %name,
            %status,
            restarts,
            failures,
            retry_ms = delay.as_millis(),
            "worker exited; scheduling restart"
        );
    }
}

async fn stop_removed(state: &mut SupervisorState) {
    let desired: BTreeSet<&str> = state
        .desired
        .iter()
        .map(|spec| spec.name.as_str())
        .collect();
    let removed: Vec<String> = state
        .running
        .keys()
        .filter(|name| !desired.contains(name.as_str()))
        .cloned()
        .collect();
    for name in removed {
        if let Some(mut managed) = state.running.remove(&name) {
            info!(worker = %name, "stopping removed worker");
            terminate(&mut managed.child).await;
        }
        state.failures.remove(&name);
    }
}

async fn start_missing(state: &mut SupervisorState, opt: &Opt) {
    let desired = state.desired.clone();
    for spec in desired {
        if state.running.contains_key(&spec.name) {
            continue;
        }
        if let Some(failure) = state.failures.get(&spec.name)
            && Instant::now() < failure.next_attempt
        {
            continue;
        }
        let mut command = Command::new(&opt.binary);
        command
            .args(&spec.args)
            .stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .kill_on_drop(true);
        match command.spawn() {
            Ok(child) => {
                info!(worker = %spec.name, pid = child.id().unwrap_or_default(), "worker started");
                let restarts = state
                    .failures
                    .get(&spec.name)
                    .map_or(0, |failure| failure.failures);
                state.running.insert(
                    spec.name.clone(),
                    Managed {
                        spec,
                        child,
                        started: Instant::now(),
                        restarts,
                    },
                );
            }
            Err(error) => {
                warn!(worker = %spec.name, %error, "worker spawn failed");
                let failures = state
                    .failures
                    .get(&spec.name)
                    .map_or(1, |failure| failure.failures.saturating_add(1));
                state.failures.insert(
                    spec.name.clone(),
                    Failure {
                        failures,
                        next_attempt: Instant::now() + restart_delay(opt, failures),
                    },
                );
            }
        }
    }
}

fn restart_delay(opt: &Opt, failures: u32) -> Duration {
    let base = opt.restart_base_ms.max(100);
    let max = opt.restart_max_ms.max(base);
    let shift = failures.saturating_sub(1).min(31);
    Duration::from_millis(base.saturating_mul(1u64 << shift).min(max))
}

async fn stop_all(state: &Arc<Mutex<SupervisorState>>) {
    let mut state = state.lock().await;
    let names: Vec<String> = state.running.keys().cloned().collect();
    for name in names {
        if let Some(mut managed) = state.running.remove(&name) {
            info!(worker = %name, "stopping worker");
            terminate(&mut managed.child).await;
        }
    }
}

async fn terminate(child: &mut Child) {
    if let Some(pid) = child.id() {
        let _ = Command::new("kill")
            .arg("-TERM")
            .arg(pid.to_string())
            .status()
            .await;
    }
    if tokio::time::timeout(Duration::from_secs(5), child.wait())
        .await
        .is_err()
    {
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
}
