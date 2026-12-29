//! Fixture-only cluster hooks (ledger admin CLIs) used for setup/cleanup.
//!
//! Assertions never depend on these outputs; they only mutate controlled
//! lifecycle state before public REST reads verify the result.

use std::process::Command;

use rust_decimal::Decimal;
use serde_json::Value;

use crate::assertions::{Failure, TestResult, require_json_object};
use crate::client::Client;
use crate::oracle::{balances_from_assets_body, decimal_text, parse_decimal_str};
use crate::stack::TestContext;

pub const DEFAULT_SPOT_LEDGER_POD: &str = "quick-spot-ledger-1-0";
pub const DEFAULT_PERP_LEDGER_POD: &str = "quick-perp-ledger-1-0";
pub const DEFAULT_PERP_LEDGER_ADDR: &str = "127.0.0.1:7210";
pub const DEFAULT_DELIVERY_POD: &str = "delivery-btc-0";
pub const DEFAULT_DELIVERY_ADDR: &str = "127.0.0.1:7500";
pub const DEFAULT_DELIVERY_MARK_ADDR: &str = "http://127.0.0.1:7505";
pub const DEFAULT_OPTIONS_POD: &str = "quick-options-ledger-0";
pub const DEFAULT_OPTIONS_ADDR: &str = "127.0.0.1:7400";

pub fn kubectl_exec_args(namespace: &str, pod: &str, command: &[String]) -> Vec<String> {
    let mut args = vec![
        "-n".to_string(),
        namespace.to_string(),
        "exec".to_string(),
        pod.to_string(),
        "--".to_string(),
    ];
    args.extend(command.iter().cloned());
    args
}

pub fn ledger_cli_command(addr: &str, args: &[&str]) -> Vec<String> {
    let mut command = vec![
        "/usr/local/bin/ledger-cli".to_string(),
        "--addr".to_string(),
        addr.to_string(),
    ];
    command.extend(args.iter().map(|value| (*value).to_string()));
    command
}

pub fn perp_cli_command(addr: &str, args: &[&str]) -> Vec<String> {
    let mut command = vec![
        "/usr/local/bin/perp-cli".to_string(),
        "--perp-addr".to_string(),
        addr.to_string(),
    ];
    command.extend(args.iter().map(|value| (*value).to_string()));
    command
}

pub fn delivery_cli_command(addr: &str, args: &[&str]) -> Vec<String> {
    let mut command = vec![
        "/usr/local/bin/delivery-cli".to_string(),
        "--delivery-addr".to_string(),
        addr.to_string(),
    ];
    command.extend(args.iter().map(|value| (*value).to_string()));
    command
}

pub fn options_cli_command(addr: &str, args: &[&str]) -> Vec<String> {
    let mut command = vec![
        "/usr/local/bin/options-cli".to_string(),
        "--options-addr".to_string(),
        addr.to_string(),
    ];
    command.extend(args.iter().map(|value| (*value).to_string()));
    command
}

pub fn run_kubectl(namespace: &str, args: &[String]) -> TestResult<String> {
    let mut full = vec!["-n".to_string(), namespace.to_string()];
    full.extend(args.iter().cloned());
    let output = Command::new("kubectl")
        .args(&full)
        .output()
        .map_err(|error| {
            Failure::new(format!(
                "fixture command kubectl {} failed to start: {error}",
                full.join(" ")
            ))
        })?;
    if !output.status.success() {
        return Err(Failure::new(format!(
            "fixture command kubectl {} exited {}: {}{}",
            full.join(" "),
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

pub fn run_kubectl_exec(namespace: &str, pod: &str, command: &[String]) -> TestResult<String> {
    let args = kubectl_exec_args(namespace, pod, command);
    let mut full = vec!["-n".to_string(), namespace.to_string()];
    full.extend(args);
    let output = Command::new("kubectl")
        .args(&full)
        .output()
        .map_err(|error| {
            Failure::new(format!(
                "fixture command kubectl {} failed to start: {error}",
                full.join(" ")
            ))
        })?;
    if !output.status.success() {
        return Err(Failure::new(format!(
            "fixture command kubectl {} exited {}: {}{}",
            full.join(" "),
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Names of Running pods whose `Ready` condition is true and that are not
/// terminating, sorted for deterministic fixture selection.
pub fn ready_pod_names(pods: &serde_json::Value) -> Vec<String> {
    let mut names: Vec<String> = pods
        .get("items")
        .and_then(serde_json::Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|pod| {
            let metadata = pod.get("metadata")?;
            if metadata
                .get("deletionTimestamp")
                .is_some_and(|value| !value.is_null())
            {
                return None;
            }
            let name = metadata.get("name")?.as_str()?.to_string();
            let phase = pod
                .get("status")
                .and_then(|status| status.get("phase"))
                .and_then(serde_json::Value::as_str);
            if phase != Some("Running") {
                return None;
            }
            let ready = pod
                .get("status")
                .and_then(|status| status.get("conditions"))
                .and_then(serde_json::Value::as_array)
                .is_some_and(|conditions| {
                    conditions.iter().any(|condition| {
                        condition.get("type").and_then(serde_json::Value::as_str) == Some("Ready")
                            && condition.get("status").and_then(serde_json::Value::as_str)
                                == Some("True")
                    })
                });
            ready.then_some(name)
        })
        .collect();
    names.sort();
    names
}

/// Delete one ready replica of the stateless order-system deployment and wait
/// until two ready replicas are serving again. Used as a fixture-only restart
/// trigger for read-after-restart continuity; assertions only observe public
/// REST reads after the pod is replaced.
pub fn restart_order_system_replica(
    ctx: &TestContext,
    timeout: std::time::Duration,
) -> TestResult<String> {
    let selector = std::env::var("API_TEST_ORDER_SYSTEM_SELECTOR")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "app.kubernetes.io/instance=quick-orders".to_string());
    let list_args = vec![
        "get".to_string(),
        "pods".to_string(),
        "-l".to_string(),
        selector.clone(),
        "-o".to_string(),
        "json".to_string(),
    ];
    let pods: serde_json::Value =
        serde_json::from_str(&run_kubectl(&ctx.settings.namespace, &list_args)?)
            .map_err(|error| Failure::new(format!("parse order-system pods JSON: {error}")))?;
    let ready = ready_pod_names(&pods);
    if ready.len() < 2 {
        return Err(Failure::new(format!(
            "order-system needs at least two ready replicas for a rolling BFF restart, found {ready:?}"
        )));
    }
    let old = ready[0].clone();
    let delete_args = vec![
        "delete".to_string(),
        "pod".to_string(),
        old.clone(),
        "--wait=false".to_string(),
    ];
    let _ = run_kubectl(&ctx.settings.namespace, &delete_args)?;
    let replaced = crate::assertions::poll_until(
        &format!("order-system replica {old} replaced"),
        timeout,
        std::time::Duration::from_millis(500),
        || {
            let pods: serde_json::Value =
                serde_json::from_str(&run_kubectl(&ctx.settings.namespace, &list_args)?).map_err(
                    |error| Failure::new(format!("parse order-system pods JSON: {error}")),
                )?;
            let ready = ready_pod_names(&pods);
            if ready.len() >= 2 && !ready.iter().any(|name| name == &old) {
                Ok(Some(ready))
            } else {
                Ok(None)
            }
        },
    )?;
    let _ = replaced;
    Ok(old)
}

pub fn spot_ledger_cli(ctx: &TestContext, args: &[&str]) -> TestResult<String> {
    let pod = std::env::var("API_TEST_SPOT_LEDGER_POD")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| ctx.settings.ledger_pod.clone());
    let command = ledger_cli_command(&ctx.settings.ledger_addr, args);
    run_kubectl_exec(&ctx.settings.namespace, &pod, &command)
}

pub fn set_spot_target_close_only(
    ctx: &TestContext,
    target: &str,
    close_only: bool,
    reason: &str,
) -> TestResult<String> {
    if close_only {
        spot_ledger_cli(
            ctx,
            &["close-target", "--target", target, "--reason", reason],
        )
    } else {
        spot_ledger_cli(ctx, &["open-target", "--target", target])
    }
}

pub fn delivery_ledger_cli(ctx: &TestContext, args: &[&str]) -> TestResult<String> {
    let pod = std::env::var("API_TEST_DELIVERY_POD")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_DELIVERY_POD.to_string());
    let addr = std::env::var("API_TEST_DELIVERY_ADDR")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_DELIVERY_ADDR.to_string());
    let command = delivery_cli_command(&addr, args);
    run_kubectl_exec(&ctx.settings.namespace, &pod, &command)
}

/// Run one deterministic delivery-expiry worker tick through the fixture pod.
pub fn delivery_expiry_once(
    ctx: &TestContext,
    contract: &str,
    mark_addr: &str,
    cancel_grace_ms: &str,
) -> TestResult<String> {
    let pod = std::env::var("API_TEST_DELIVERY_POD")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_DELIVERY_POD.to_string());
    let addr = std::env::var("API_TEST_DELIVERY_ADDR")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_DELIVERY_ADDR.to_string());
    let command = vec![
        "/usr/local/bin/delivery-expiry".to_string(),
        "--ledger-addr".to_string(),
        addr,
        "--contract".to_string(),
        contract.to_string(),
        "--mark-addr".to_string(),
        mark_addr.to_string(),
        "--cancel-grace-ms".to_string(),
        cancel_grace_ms.to_string(),
        "--once".to_string(),
    ];
    run_kubectl_exec(&ctx.settings.namespace, &pod, &command)
}

pub fn options_ledger_cli(ctx: &TestContext, args: &[&str]) -> TestResult<String> {
    let pod = std::env::var("API_TEST_OPTIONS_POD")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_OPTIONS_POD.to_string());
    let addr = std::env::var("API_TEST_OPTIONS_ADDR")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_OPTIONS_ADDR.to_string());
    let command = options_cli_command(&addr, args);
    run_kubectl_exec(&ctx.settings.namespace, &pod, &command)
}

pub fn perp_ledger_cli(ctx: &TestContext, args: &[&str]) -> TestResult<String> {
    let pod = std::env::var("API_TEST_PERP_LEDGER_POD")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_PERP_LEDGER_POD.to_string());
    let addr = std::env::var("API_TEST_PERP_LEDGER_ADDR")
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| DEFAULT_PERP_LEDGER_ADDR.to_string());
    let command = perp_cli_command(&addr, args);
    run_kubectl_exec(&ctx.settings.namespace, &pod, &command)
}

/// Deterministic second account for cross-user isolation assertions.
///
/// In unique-user mode this is the seeded `other_user` slot. In fixed-user
/// mode it is a stable sibling account whose spot balances are topped up with
/// the fixture-only ledger CLI before any public transfer.
pub fn top_up_amount(current: Decimal, target: Decimal) -> Decimal {
    if current >= target {
        Decimal::ZERO
    } else {
        target - current
    }
}

pub fn isolation_user(ctx: &TestContext, spot_funds: &[(&str, &str)]) -> TestResult<u64> {
    if let Some(fixed) = ctx.settings.fixed_user {
        let user = fixed.saturating_add(1_000_000);
        let mut client = Client::new(&ctx.settings.base_url, ctx.settings.timeout)?;
        let response = client.get(
            "/api/v1/assets",
            &[
                ("target", ctx.profile.symbols.spot.target.clone()),
                ("user_id", user.to_string()),
            ],
        )?;
        let body = require_json_object(&response, Some(200))?.clone();
        let balances = balances_from_assets_body(&Value::Object(body))?;
        let user_text = user.to_string();
        for (asset, target_text) in spot_funds {
            let target = parse_decimal_str(target_text, "isolation target")?;
            let current = balances
                .get(*asset)
                .map(|balance| balance.free + balance.locked)
                .unwrap_or(Decimal::ZERO);
            let amount = top_up_amount(current, target);
            if amount > Decimal::ZERO {
                let amount_text = decimal_text(amount);
                spot_ledger_cli(
                    ctx,
                    &[
                        "deposit",
                        "--user",
                        &user_text,
                        "--asset",
                        asset,
                        "--amount",
                        &amount_text,
                    ],
                )?;
            }
        }
        Ok(user)
    } else {
        ctx.user("other_user")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kubectl_and_cli_command_builders_keep_order_and_flags() {
        let command = vec!["ledger-cli".to_string(), "open-target".to_string()];
        let args = kubectl_exec_args("ns", "pod", &command);
        assert_eq!(&args[..6], &["-n", "ns", "exec", "pod", "--", "ledger-cli"]);
        assert_eq!(args.last().map(String::as_str), Some("open-target"));
        let ledger = ledger_cli_command("127.0.0.1:7110", &["close-target", "--target", "1"]);
        assert_eq!(
            &ledger[..3],
            &["/usr/local/bin/ledger-cli", "--addr", "127.0.0.1:7110"]
        );
        assert_eq!(ledger.len(), 6);
        let perp = perp_cli_command("127.0.0.1:7210", &["funding"]);
        assert_eq!(
            &perp[..3],
            &["/usr/local/bin/perp-cli", "--perp-addr", "127.0.0.1:7210"]
        );
        assert_eq!(perp.last().map(String::as_str), Some("funding"));
    }

    #[test]
    fn top_up_amount_only_tops_up_shortfall() {
        assert_eq!(
            top_up_amount(Decimal::from(90), Decimal::from(100)),
            Decimal::from(10)
        );
        assert_eq!(
            top_up_amount(Decimal::from(100), Decimal::from(100)),
            Decimal::ZERO
        );
        assert_eq!(
            top_up_amount(Decimal::from(120), Decimal::from(100)),
            Decimal::ZERO
        );
    }

    #[test]
    fn ready_pod_selection_requires_running_ready_and_not_terminating() {
        let pods = serde_json::json!({"items": [
            {"metadata": {"name": "b"}, "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]}},
            {"metadata": {"name": "a", "deletionTimestamp": "2026-12-29T00:00:00Z"}, "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]}},
            {"metadata": {"name": "c"}, "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "False"}]}},
            {"metadata": {"name": "d"}, "status": {"phase": "Pending", "conditions": [{"type": "Ready", "status": "True"}]}},
            {"metadata": {"name": "z"}, "status": {"phase": "Running", "conditions": [{"type": "Ready", "status": "True"}]}}
        ]});
        assert_eq!(
            ready_pod_names(&pods),
            vec!["b".to_string(), "z".to_string()]
        );
        assert_eq!(
            ready_pod_names(&serde_json::json!({})),
            Vec::<String>::new()
        );
    }
}
