//! Supervisor-mode add/remove proof: adding a child must not restart existing children.

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use reqwest::Client;
use serde_json::{Value, json};
use tokio::process::{Child, Command};
use tokio::time::sleep;

fn shifted(port: u16) -> u16 {
    port.checked_add(crate::common::port_offset())
        .expect("supervisor test port exceeds 65535")
}

fn free_addrs(count: usize) -> Vec<String> {
    let listeners: Vec<std::net::TcpListener> = (0..count)
        .map(|_| std::net::TcpListener::bind("127.0.0.1:0").expect("reserve supervisor port"))
        .collect();
    let addrs = listeners
        .iter()
        .map(|listener| {
            listener
                .local_addr()
                .expect("supervisor port address")
                .to_string()
        })
        .collect();
    drop(listeners);
    addrs
}

fn free_addr() -> String {
    free_addrs(1).remove(0)
}

fn supervisor_logs(dir: &std::path::Path) -> String {
    let stdout = std::fs::read_to_string(dir.join("supervisor.stdout.log")).unwrap_or_default();
    let stderr = std::fs::read_to_string(dir.join("supervisor.stderr.log")).unwrap_or_default();
    format!("stdout:\n{stdout}\nstderr:\n{stderr}")
}

fn temp_dir() -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    // Integration tests get a target-owned temp dir from Cargo. Prefer it over
    // the system temp dir because some CI sandboxes mount /tmp noexec and the
    // dummy child is a shell script.
    let base = option_env!("CARGO_TARGET_TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join(format!(
        "match-supervisor-it-{}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        seq
    ))
}

fn script(dir: &std::path::Path) -> PathBuf {
    let path = dir.join("dummy-engine.sh");
    let content = format!(
        r#"#!/bin/sh
dir="{}"
name=""
while [ $# -gt 0 ]; do
  case "$1" in
    --instance-prefix) name="$2"; shift 2 ;;
    *) shift ;;
  esac
done
echo $$ > "$dir/$name.pid"
while :; do sleep 1; done
"#,
        dir.display()
    );
    std::fs::write(&path, content).unwrap();
    let mut permissions = std::fs::metadata(&path).unwrap().permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(&path, permissions).unwrap();
    path
}

fn write_processes(path: &std::path::Path, processes: &[(&str, u16)]) {
    let processes: Vec<Value> = processes
        .iter()
        .enumerate()
        .map(|(slot, (name, port))| {
            json!({
                "name": name,
                "slot": slot,
                "httpPort": shifted(*port),
                "raftPort": shifted(*port + 1000),
            })
        })
        .collect();
    std::fs::write(
        path,
        serde_json::to_vec_pretty(&json!({ "processes": processes })).unwrap(),
    )
    .unwrap();
}

fn write_processes_with_market_data(
    path: &std::path::Path,
    processes: &[(&str, u16, Option<Value>)],
) {
    let processes: Vec<Value> = processes
        .iter()
        .enumerate()
        .map(|(slot, (name, port, market_data))| {
            let mut process = json!({
                "name": name,
                "slot": slot,
                "httpPort": shifted(*port),
                "raftPort": shifted(*port + 1000),
            });
            if let Some(market_data) = market_data {
                process["marketData"] = market_data.clone();
            }
            process
        })
        .collect();
    std::fs::write(
        path,
        serde_json::to_vec_pretty(&json!({ "processes": processes })).unwrap(),
    )
    .unwrap();
}

async fn status(client: &Client, addr: &str) -> Option<Value> {
    client
        .get(format!("http://{addr}/processes"))
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()
}

async fn running(client: &Client, addr: &str) -> Option<Vec<String>> {
    let body = status(client, addr).await?;
    Some(
        body["running"]
            .as_array()?
            .iter()
            .filter_map(|row| row["name"].as_str().map(str::to_string))
            .collect(),
    )
}

async fn wait_for(client: &Client, addr: &str, names: &[&str], timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Some(current) = running(client, addr).await
            && current.len() == names.len()
            && names.iter().all(|name| current.iter().any(|n| n == name))
        {
            return true;
        }
        sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn start_supervisor(
    dir: &std::path::Path,
    config: &std::path::Path,
    engine: &std::path::Path,
    addr: &str,
    extra: &[&str],
) -> Child {
    let mut command = Command::new(env!("CARGO_BIN_EXE_match_supervisor"));
    let stdout =
        std::fs::File::create(dir.join("supervisor.stdout.log")).expect("supervisor stdout");
    let stderr =
        std::fs::File::create(dir.join("supervisor.stderr.log")).expect("supervisor stderr");
    command
        .arg("--config")
        .arg(config)
        .arg("--id")
        .arg("1")
        .arg("--pod-fqdn")
        .arg("127.0.0.1")
        .arg("--data-dir")
        .arg(dir)
        .arg("--engine-bin")
        .arg(engine)
        .arg("--supervisor-addr")
        .arg(addr)
        .arg("--poll-interval-ms")
        .arg("100")
        .args(extra)
        .kill_on_drop(true)
        .stdout(Stdio::from(stdout))
        .stderr(Stdio::from(stderr));
    command.spawn().expect("start supervisor")
}

/// Wait until `path` holds a readable pid.
///
/// The dummy child writes its pid with `echo > file`, which creates and
/// truncates the file before the digits land. Waiting for mere existence races
/// a reader on a loaded runner, so require the content to parse.
async fn wait_for_pid(path: &std::path::Path, timeout: Duration) -> bool {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if read_pid(path).is_some() {
            return true;
        }
        sleep(Duration::from_millis(50)).await;
    }
    false
}

#[tokio::test]
async fn changing_market_data_restarts_only_the_affected_child() {
    let dir = temp_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("processes.json");
    let engine = script(&dir);
    write_processes(&config, &[("alpha", 39191), ("beta", 39192)]);
    let addr = free_addr();

    let mut supervisor = start_supervisor(&dir, &config, &engine, &addr, &[]).await;
    let client = Client::builder()
        .timeout(crate::common::wait_secs(2))
        .build()
        .unwrap();
    assert!(
        wait_for(
            &client,
            &addr,
            &["alpha", "beta"],
            crate::common::wait_secs(10)
        )
        .await,
        "children did not start\n{}",
        supervisor_logs(&dir)
    );
    assert!(
        wait_for_pid(&dir.join("alpha.pid"), crate::common::wait_secs(5)).await,
        "alpha did not write its pid"
    );
    assert!(
        wait_for_pid(&dir.join("beta.pid"), crate::common::wait_secs(5)).await,
        "beta did not write its pid"
    );
    let alpha_before = read_pid(&dir.join("alpha.pid")).expect("alpha pid");
    let beta_before = read_pid(&dir.join("beta.pid")).expect("beta pid");

    let market_data = json!({
        "channel": "aeron:udp?endpoint=239.1.2.1:24001|ttl=1",
        "dir": dir.join("market-data").display().to_string(),
        "embedded": true,
        "heartbeatMs": 1000,
        "statusEvery": 10,
        "streamBase": 2001,
    });
    write_processes_with_market_data(
        &config,
        &[("alpha", 39191, Some(market_data)), ("beta", 39192, None)],
    );

    let start = Instant::now();
    let alpha_after = loop {
        let current = read_pid(&dir.join("alpha.pid"));
        if let Some(current) = current
            && current != alpha_before
            && process_alive(current)
        {
            break current;
        }
        assert!(
            start.elapsed() < crate::common::wait_secs(10),
            "alpha did not restart after its market-data configuration changed"
        );
        sleep(Duration::from_millis(100)).await;
    };
    let beta_after = read_pid(&dir.join("beta.pid")).expect("beta pid after change");
    assert_eq!(
        beta_after, beta_before,
        "beta restarted when alpha's market-data configuration changed"
    );
    assert_ne!(alpha_after, alpha_before, "alpha kept its old pid");
    assert_eq!(
        unsafe { libc::kill(beta_before, 0) },
        0,
        "beta is not alive"
    );

    unsafe {
        libc::kill(supervisor.id().unwrap() as i32, libc::SIGTERM);
    }
    let _ = tokio::time::timeout(crate::common::wait_secs(10), supervisor.wait()).await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn adding_a_process_does_not_restart_existing_children() {
    let dir = temp_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("processes.json");
    let engine = script(&dir);
    write_processes(&config, &[("alpha", 39101)]);
    let supervisor_addr = free_addr();

    let mut supervisor = start_supervisor(&dir, &config, &engine, &supervisor_addr, &[]).await;
    let client = Client::builder()
        .timeout(crate::common::wait_secs(2))
        .build()
        .unwrap();

    assert!(
        wait_for(
            &client,
            &supervisor_addr,
            &["alpha"],
            crate::common::wait_secs(10)
        )
        .await,
        "alpha did not start\n{}",
        supervisor_logs(&dir)
    );
    assert!(
        wait_for_pid(&dir.join("alpha.pid"), crate::common::wait_secs(5)).await,
        "alpha did not write its pid"
    );
    let alpha_pid = std::fs::read_to_string(dir.join("alpha.pid")).expect("alpha pid");
    let alpha_pid = alpha_pid.trim().parse::<i32>().unwrap();

    write_processes(&config, &[("alpha", 39101), ("beta", 39102)]);
    assert!(
        wait_for(
            &client,
            &supervisor_addr,
            &["alpha", "beta"],
            crate::common::wait_secs(10)
        )
        .await,
        "beta did not start"
    );
    assert!(
        wait_for_pid(&dir.join("beta.pid"), crate::common::wait_secs(5)).await,
        "beta did not write its pid"
    );
    let alpha_after = std::fs::read_to_string(dir.join("alpha.pid"))
        .expect("alpha pid after add")
        .trim()
        .parse::<i32>()
        .unwrap();
    let beta_pid = std::fs::read_to_string(dir.join("beta.pid"))
        .expect("beta pid")
        .trim()
        .parse::<i32>()
        .unwrap();
    assert_eq!(
        alpha_pid, alpha_after,
        "alpha was restarted when beta was added"
    );
    assert_eq!(unsafe { libc::kill(alpha_pid, 0) }, 0, "alpha is not alive");

    write_processes(&config, &[("beta", 39102)]);
    assert!(
        wait_for(
            &client,
            &supervisor_addr,
            &["beta"],
            crate::common::wait_secs(10)
        )
        .await,
        "alpha was not removed"
    );
    let beta_after = std::fs::read_to_string(dir.join("beta.pid"))
        .expect("beta pid after remove")
        .trim()
        .parse::<i32>()
        .unwrap();
    assert_eq!(
        beta_pid, beta_after,
        "beta was restarted when alpha was removed"
    );
    assert_ne!(
        unsafe { libc::kill(alpha_pid, 0) },
        0,
        "alpha is still running after removal"
    );

    unsafe {
        libc::kill(supervisor.id().unwrap() as i32, libc::SIGTERM);
    }
    let _ = tokio::time::timeout(crate::common::wait_secs(10), supervisor.wait()).await;
    let _ = std::fs::remove_dir_all(dir);
}

fn read_pid(path: &std::path::Path) -> Option<i32> {
    std::fs::read_to_string(path)
        .ok()?
        .trim()
        .parse::<i32>()
        .ok()
}

fn process_alive(pid: i32) -> bool {
    unsafe { libc::kill(pid, 0) == 0 }
}

async fn wait_for_restart(
    client: &Client,
    addr: &str,
    name: &str,
    old_pid: u32,
    timeout: Duration,
) -> Option<(u32, u32)> {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Some(body) = status(client, addr).await
            && let Some(row) = body["running"]
                .as_array()?
                .iter()
                .find(|row| row["name"] == name)
        {
            let pid = row["pid"].as_u64().unwrap_or_default() as u32;
            let restarts = row["restarts"].as_u64().unwrap_or_default() as u32;
            if pid != 0 && pid != old_pid && restarts >= 1 {
                return Some((pid, restarts));
            }
        }
        sleep(Duration::from_millis(100)).await;
    }
    None
}

#[tokio::test]
async fn max_processes_rejects_excess_children() {
    let addr = free_addr();
    let dir = temp_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("processes.json");
    let engine = script(&dir);
    write_processes(&config, &[("alpha", 39111), ("beta", 39112)]);

    let mut supervisor = start_supervisor(
        &dir,
        &config,
        &engine,
        &addr,
        &["--max-processes", "1", "--restart-base-ms", "100"],
    )
    .await;
    let client = Client::builder()
        .timeout(crate::common::wait_secs(2))
        .build()
        .unwrap();

    assert!(
        wait_for(&client, &addr, &["alpha"], crate::common::wait_secs(10)).await,
        "alpha did not start\n{}",
        supervisor_logs(&dir)
    );
    sleep(Duration::from_millis(300)).await;
    let body = status(&client, &addr).await.expect("status");
    let running: Vec<&str> = body["running"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["name"].as_str())
        .collect();
    assert_eq!(running, vec!["alpha"]);
    let rejected: Vec<&str> = body["rejected"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|row| row["name"].as_str())
        .collect();
    assert_eq!(rejected, vec!["beta"]);
    assert!(!dir.join("beta.pid").exists(), "beta must not be started");

    unsafe {
        libc::kill(supervisor.id().unwrap() as i32, libc::SIGTERM);
    }
    let _ = tokio::time::timeout(crate::common::wait_secs(10), supervisor.wait()).await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn crashed_child_restarts_with_a_backoff_count() {
    let addr = free_addr();
    let dir = temp_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("processes.json");
    let engine = script(&dir);
    write_processes(&config, &[("alpha", 39121)]);

    let mut supervisor = start_supervisor(
        &dir,
        &config,
        &engine,
        &addr,
        &[
            "--restart-base-ms",
            "100",
            "--restart-max-ms",
            "400",
            "--restart-stable-ms",
            "60000",
        ],
    )
    .await;
    let client = Client::builder()
        .timeout(crate::common::wait_secs(2))
        .build()
        .unwrap();

    assert!(
        wait_for(&client, &addr, &["alpha"], crate::common::wait_secs(10)).await,
        "alpha did not start\n{}",
        supervisor_logs(&dir)
    );
    assert!(
        wait_for_pid(&dir.join("alpha.pid"), crate::common::wait_secs(5)).await,
        "alpha did not write its pid"
    );
    let old_pid = read_pid(&dir.join("alpha.pid")).expect("alpha pid");
    unsafe {
        libc::kill(old_pid, libc::SIGKILL);
    }
    let (new_pid, restarts) = wait_for_restart(
        &client,
        &addr,
        "alpha",
        old_pid as u32,
        crate::common::wait_secs(10),
    )
    .await
    .expect("alpha did not restart");
    assert_ne!(new_pid as i32, old_pid);
    assert!(restarts >= 1);

    unsafe {
        libc::kill(supervisor.id().unwrap() as i32, libc::SIGTERM);
    }
    let _ = tokio::time::timeout(crate::common::wait_secs(10), supervisor.wait()).await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn startup_stops_orphans_from_a_killed_supervisor() {
    let addrs = free_addrs(2);
    let first_addr = addrs[0].clone();
    let second_addr = addrs[1].clone();
    let dir = temp_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("processes.json");
    let engine = script(&dir);
    write_processes(&config, &[("alpha", 39131)]);
    let extra = ["--restart-base-ms", "100"];

    let mut first = start_supervisor(&dir, &config, &engine, &first_addr, &extra).await;
    let client = Client::builder()
        .timeout(crate::common::wait_secs(2))
        .build()
        .unwrap();
    assert!(
        wait_for(
            &client,
            &first_addr,
            &["alpha"],
            crate::common::wait_secs(10)
        )
        .await,
        "alpha did not start\n{}",
        supervisor_logs(&dir)
    );
    assert!(
        wait_for_pid(&dir.join("alpha.pid"), crate::common::wait_secs(5)).await,
        "alpha did not write its pid"
    );
    let orphan_pid = read_pid(&dir.join("alpha.pid")).expect("alpha pid");

    unsafe {
        libc::kill(first.id().unwrap() as i32, libc::SIGKILL);
    }
    let _ = tokio::time::timeout(crate::common::wait_secs(10), first.wait()).await;
    assert!(
        process_alive(orphan_pid),
        "the child should outlive a SIGKILLed supervisor"
    );

    let mut second = start_supervisor(&dir, &config, &engine, &second_addr, &extra).await;
    let start = Instant::now();
    let mut replacement = None;
    while start.elapsed() < Duration::from_secs(15) {
        if let Some(pid) = read_pid(&dir.join("alpha.pid"))
            && pid != orphan_pid
            && process_alive(pid)
        {
            replacement = Some(pid);
            break;
        }
        sleep(Duration::from_millis(100)).await;
    }
    let replacement = replacement.expect("supervisor did not start a replacement child");
    assert_ne!(replacement, orphan_pid);
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(5) && process_alive(orphan_pid) {
        sleep(Duration::from_millis(100)).await;
    }
    assert!(!process_alive(orphan_pid), "orphaned child is still alive");

    unsafe {
        libc::kill(second.id().unwrap() as i32, libc::SIGTERM);
    }
    let _ = tokio::time::timeout(crate::common::wait_secs(10), second.wait()).await;
    let _ = std::fs::remove_dir_all(dir);
}

#[tokio::test]
async fn retired_data_dirs_are_pruned_after_the_retention_window() {
    let dir = temp_dir();
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("processes.json");
    let engine = script(&dir);
    write_processes(&config, &[("live", 39201)]);
    let addr = free_addr();

    // `live-1` is active (id 1 + raftIdOffset 0). `retired-1` is old enough to
    // prune; `recent-1` is a fresh orphan and must survive the startup pass.
    for name in ["live-1", "retired-1", "recent-1"] {
        let path = dir.join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("marker"), name).unwrap();
    }
    tokio::process::Command::new("touch")
        .arg("-t")
        .arg("200001010000")
        .arg(dir.join("retired-1"))
        .status()
        .await
        .expect("backdate retired data dir");

    let mut supervisor = start_supervisor(
        &dir,
        &config,
        &engine,
        &addr,
        &["--data-retention-days", "1"],
    )
    .await;
    let client = Client::builder()
        .timeout(crate::common::wait_secs(2))
        .build()
        .unwrap();
    assert!(
        wait_for(&client, &addr, &["live"], crate::common::wait_secs(10)).await,
        "live child did not start\n{}",
        supervisor_logs(&dir)
    );

    let start = Instant::now();
    while start.elapsed() < crate::common::wait_secs(10) && dir.join("retired-1").exists() {
        sleep(Duration::from_millis(100)).await;
    }
    assert!(
        !dir.join("retired-1").exists(),
        "retired data dir was not pruned\n{}",
        supervisor_logs(&dir)
    );
    assert!(
        dir.join("live-1").exists(),
        "the active child's data dir must be kept"
    );
    assert!(
        dir.join("recent-1").exists(),
        "a fresh orphan is inside the retention window and must be kept"
    );

    unsafe {
        libc::kill(supervisor.id().unwrap() as i32, libc::SIGTERM);
    }
    let _ = tokio::time::timeout(crate::common::wait_secs(10), supervisor.wait()).await;
    let _ = std::fs::remove_dir_all(dir);
}
