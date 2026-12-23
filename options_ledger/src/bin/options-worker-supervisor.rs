//! Supervisor for the stateless options workers.
//!
//! One pod runs one supervisor process and one long-lived child per worker.
//! The child list is rendered into a ConfigMap; adding/removing a contract
//! starts/stops one child without changing the pod template. A child may name
//! its own binary, so the same supervisor hosts expiry, risk, dispatcher,
//! ingestor and bridge children. The supervisor restarts failed children with
//! bounded backoff and exposes `/health`, `/ready` and `/processes` for
//! Kubernetes probes and diagnostics.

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
    about = "Supervisor for stateless options workers"
)]
struct Opt {
    /// Rendered worker list (mounted from the options ConfigMap).
    #[arg(long, default_value = "/etc/options/workers.json")]
    config: std::path::PathBuf,
    /// Default worker binary when a worker entry does not name one, e.g.
    /// /usr/local/bin/options-risk.
    #[arg(long)]
    binary: Option<std::path::PathBuf>,
    /// HTTP listen address for health/readiness/diagnostics.
    #[arg(long, default_value = "0.0.0.0:9090")]
    supervisor_addr: String,
    /// Maximum number of children started from the rendered list.
    #[arg(long, default_value_t = 256)]
    max_processes: usize,
    /// Maximum missing/changed children started per reconcile tick. A catalog
    /// revision that rewrites many child specs rolls them in bounded batches
    /// instead of restarting every child at once.
    #[arg(long, default_value_t = 8)]
    max_starts_per_tick: usize,
    /// Maximum removed/changed children stopped per reconcile tick.
    #[arg(long, default_value_t = 8)]
    max_stops_per_tick: usize,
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
    /// Optional per-worker binary; falls back to `--binary`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    binary: Option<std::path::PathBuf>,
    #[serde(default)]
    args: Vec<String>,
}

impl WorkerSpec {
    fn resolved_binary<'a>(
        &'a self,
        default: Option<&'a std::path::Path>,
    ) -> Option<&'a std::path::Path> {
        self.binary.as_deref().or(default)
    }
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
    binary: Option<String>,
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
                    binary: managed
                        .spec
                        .binary
                        .as_ref()
                        .map(|binary| binary.display().to_string()),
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
            if spec.resolved_binary(opt.binary.as_deref()).is_none() {
                rejected.push(Rejected {
                    name: spec.name,
                    reason: "no binary configured (worker.binary or --binary)".to_string(),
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
    // A config change (daily listing, image rollout) can rewrite every child
    // spec at once. Stop and start in bounded batches so the cell never loses
    // all of its risk/expiry/ingest capacity in one reconcile tick.
    let mut stop_budget = opt.max_stops_per_tick.max(1);
    stop_removed(&mut state, &mut stop_budget).await;
    stop_changed(&mut state, &mut stop_budget).await;
    start_missing(&mut state, opt).await;
}

/// True when `name` is still desired but its binary/args changed. A changed
/// worker must be replaced; otherwise a `workers.json` update (interval,
/// contract, target) only takes effect after the supervisor pod restarts.
fn spec_changed(desired: &[WorkerSpec], name: &str, running: &WorkerSpec) -> bool {
    desired
        .iter()
        .find(|spec| spec.name == name)
        .is_some_and(|spec| spec != running)
}

async fn stop_changed(state: &mut SupervisorState, budget: &mut usize) {
    let changed: Vec<String> = state
        .running
        .iter()
        .filter(|(name, managed)| spec_changed(&state.desired, name, &managed.spec))
        .map(|(name, _)| name.clone())
        .collect();
    for name in changed {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        if let Some(mut managed) = state.running.remove(&name) {
            info!(worker = %name, "stopping changed worker");
            terminate(&mut managed.child).await;
        }
        state.failures.remove(&name);
    }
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

async fn stop_removed(state: &mut SupervisorState, budget: &mut usize) {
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
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        if let Some(mut managed) = state.running.remove(&name) {
            info!(worker = %name, "stopping removed worker");
            terminate(&mut managed.child).await;
        }
        state.failures.remove(&name);
    }
}

async fn start_missing(state: &mut SupervisorState, opt: &Opt) {
    let desired = state.desired.clone();
    let now = Instant::now();
    let running: BTreeSet<String> = state.running.keys().cloned().collect();
    let blocked: BTreeSet<String> = state
        .failures
        .iter()
        .filter(|(_, failure)| now < failure.next_attempt)
        .map(|(name, _)| name.clone())
        .collect();
    let batch = start_batch(&desired, &running, &blocked, opt.max_starts_per_tick.max(1));
    for spec in desired
        .into_iter()
        .enumerate()
        .filter_map(|(index, spec)| batch.contains(&index).then_some(spec))
    {
        let Some(binary) = spec.resolved_binary(opt.binary.as_deref()) else {
            warn!(worker = %spec.name, "no binary configured; worker cannot start");
            continue;
        };
        let mut command = Command::new(binary);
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

/// Indices of desired children to start this tick, in desired order. Dispatcher
/// and ingest singletons come first in the rendered list, so a large first
/// start bounds the batch to the components that restore the cell's write and
/// event path before the per-contract sweeps.
fn start_batch(
    desired: &[WorkerSpec],
    running: &BTreeSet<String>,
    blocked: &BTreeSet<String>,
    limit: usize,
) -> BTreeSet<usize> {
    desired
        .iter()
        .enumerate()
        .filter(|(_, spec)| !running.contains(&spec.name) && !blocked.contains(&spec.name))
        .map(|(index, _)| index)
        .take(limit.max(1))
        .collect()
}

fn restart_delay(opt: &Opt, failures: u32) -> Duration {
    let base = opt.restart_base_ms.max(100);
    let max = opt.restart_max_ms.max(base);
    let shift = failures.saturating_sub(1).min(31);
    Duration::from_millis(base.saturating_mul(1u64 << shift).min(max))
}

async fn stop_all(state: &Arc<Mutex<SupervisorState>>) {
    let mut state = state.lock().await;
    // A combined pod can host hundreds of children. Signal them all at once so
    // a slow child cannot consume the pod's termination grace period before
    // the others receive SIGTERM.
    let running = std::mem::take(&mut state.running);
    let stops = running.into_values().map(|mut managed| {
        info!(worker = %managed.spec.name, "stopping worker");
        async move {
            terminate(&mut managed.child).await;
        }
    });
    futures::future::join_all(stops).await;
}

async fn terminate(child: &mut Child) {
    if let Some(pid) = child.id() {
        let _ = Command::new("kill")
            .arg("-TERM")
            .arg(pid.to_string())
            .status()
            .await;
    }
    // A batched expiry/risk tick or an ingestor page may still be finishing
    // when a retired contract removes or changes a child. Give the worker the
    // same drain budget as an engine child before escalating to SIGKILL; the
    // supervisor pod's 60 s termination grace still bounds the shutdown.
    if tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .is_err()
    {
        let _ = child.start_kill();
        let _ = child.wait().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_spec_accepts_a_per_worker_binary() {
        let spec: WorkerSpec = serde_json::from_value(serde_json::json!({
            "name": "dispatcher",
            "binary": "/usr/local/bin/options-dispatcher",
            "args": ["--ledger-addr", "ledger:7400"]
        }))
        .unwrap();
        assert_eq!(
            spec.resolved_binary(Some(std::path::Path::new("/bin/default"))),
            Some(std::path::Path::new("/usr/local/bin/options-dispatcher"))
        );
    }

    #[test]
    fn supervisor_replaces_a_worker_whose_spec_changed() {
        let desired = vec![WorkerSpec {
            name: "risk-1".to_string(),
            binary: None,
            args: vec![
                "--contract".to_string(),
                "1".to_string(),
                "--interval-ms".to_string(),
                "2000".to_string(),
            ],
        }];
        assert!(!spec_changed(&desired, "risk-1", &desired[0]));
        let mut stale = desired[0].clone();
        stale.args[3] = "1000".to_string();
        assert!(spec_changed(&desired, "risk-1", &stale));
        let removed = WorkerSpec {
            name: "risk-2".to_string(),
            ..desired[0].clone()
        };
        assert!(!spec_changed(&desired, "risk-2", &removed));
    }

    #[test]
    fn start_batches_are_bounded_and_keep_render_order() {
        let desired: Vec<WorkerSpec> = ["dispatcher", "ingestor", "risk-0", "risk-1", "risk-2"]
            .iter()
            .map(|name| WorkerSpec {
                name: (*name).to_string(),
                binary: None,
                args: Vec::new(),
            })
            .collect();
        let running = BTreeSet::from(["risk-0".to_string()]);
        let blocked = BTreeSet::from(["ingestor".to_string()]);
        let batch = start_batch(&desired, &running, &blocked, 2);
        assert_eq!(batch, BTreeSet::from([0, 3]));
        assert!(start_batch(&desired, &running, &blocked, 0).len() == 1);
        assert_eq!(start_batch(&desired, &running, &blocked, 64).len(), 3);
    }

    #[test]
    fn worker_spec_falls_back_to_the_default_binary() {
        let spec: WorkerSpec = serde_json::from_value(serde_json::json!({
            "name": "risk-1",
            "args": ["--contract", "1"]
        }))
        .unwrap();
        assert_eq!(
            spec.resolved_binary(Some(std::path::Path::new("/usr/local/bin/options-risk"))),
            Some(std::path::Path::new("/usr/local/bin/options-risk"))
        );
        assert_eq!(spec.resolved_binary(None), None);
    }
}
