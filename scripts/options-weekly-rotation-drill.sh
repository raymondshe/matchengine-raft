#!/usr/bin/env bash
# Weekly options-chain rotation and administrative-cleanup drill.
#
#   ./scripts/options-weekly-rotation-drill.sh status    # read-only snapshot
#   ./scripts/options-weekly-rotation-drill.sh rotate    # stage a small weekly
#                                                         # date, prove zero
#                                                         # restarts, close it
#                                                         # through the manager
#                                                         # API, verify workers /
#                                                         # targets / engine /
#                                                         # shard cleanup, and
#                                                         # restore the baseline
#   ./scripts/options-weekly-rotation-drill.sh restore   # recover saved state
#   ./scripts/options-weekly-rotation-drill.sh verify    # check baseline/leaks
#
# The active static 20-contract chain (quick-options-261225) is never closed.
# The drill stages a temporary one-strike weekly chain on the same
# OptionLedgerService through the public manager API, verifies the existing
# pods keep UID/restart counts while the new date materializes, then calls
# POST /api/v1/option-ledger-services/{name}/chains/{date}/close and verifies
# the operator drains workers/targets/engine children and removes the generated
# CRs and per-date shard. The original listing policy is restored at the end
# (retiredDates retains the drill date). Ledger history and PVC retention are
# intentionally untouched.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
export ROOT
exec python3 - "$@" <<'PY'
from __future__ import annotations

import copy
import json
import os
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

NS = os.environ.get("NS", "match-quickstart")
SERVICE = os.environ.get("SERVICE", "quick-options-ledger")
MANAGER = os.environ.get("MANAGER", "http://127.0.0.1:8099").rstrip("/")
BFF = os.environ.get("BFF", "http://127.0.0.1:18081").rstrip("/")
STATE = Path(os.environ.get("STATE", "/tmp/options-weekly-rotation-drill.json"))
TIMEOUT = int(os.environ.get("TIMEOUT", "300"))
DRILL_ANCHOR = os.environ.get("DRILL_ANCHOR", "650")
DRILL_WEEKDAY = os.environ.get("EXPIRY_WEEKDAY", "friday")
DEFAULT_KUBECTL = "/Applications/OrbStack.app/Contents/MacOS/xbin/kubectl"
KUBECTL = os.environ.get("KUBECTL") or (
    DEFAULT_KUBECTL if Path(DEFAULT_KUBECTL).exists() else shutil.which("kubectl") or "kubectl"
)
ORDER_TARGETS_CM = os.environ.get("ORDER_TARGETS_CM", "quick-orders-options-targets")


def step(text: str) -> None:
    print(f"\n== {text}", flush=True)


def ok(text: str) -> None:
    print(f"ok   {text}", flush=True)


class DrillError(Exception):
    pass


def die(text: str) -> None:
    raise DrillError(text)


def kc(*args: str, check: bool = True, stdin: str | None = None) -> subprocess.CompletedProcess:
    proc = subprocess.run(
        [KUBECTL, "-n", NS, *args],
        input=stdin,
        capture_output=True,
        text=True,
    )
    if check and proc.returncode != 0:
        raise RuntimeError(f"kubectl {' '.join(args)}: {proc.stderr.strip() or proc.stdout.strip()}")
    return proc


def kc_json(*args: str):
    return json.loads(kc(*args).stdout)


def http_json(method: str, path: str, body=None, base: str = MANAGER, timeout: int = 15):
    data = None if body is None else json.dumps(body).encode()
    request = urllib.request.Request(base + path, data=data, method=method)
    request.add_header("Accept", "application/json")
    if data is not None:
        request.add_header("Content-Type", "application/json")
    try:
        with urllib.request.urlopen(request, timeout=timeout) as response:
            raw = response.read()
    except urllib.error.HTTPError as error:
        raw = error.read().decode(errors="replace")
        raise RuntimeError(f"{method} {path} -> HTTP {error.code}: {raw[:1000]}") from error
    except urllib.error.URLError as error:
        raise RuntimeError(f"{method} {base + path}: {error}") from error
    return json.loads(raw) if raw else None


def manager_service():
    return http_json("GET", f"/api/v1/option-ledger-services/{SERVICE}")["optionLedgerService"]


def put_service(service):
    payload = {
        "name": service["name"],
        "namespace": service.get("namespace", NS),
        "spec": service["spec"],
    }
    return http_json("PUT", f"/api/v1/option-ledger-services/{SERVICE}", payload)


def option_targets():
    body = http_json("GET", "/api/v1/backends", base=BFF)
    return [row for row in body.get("targets", []) if row.get("product") == "options"]


def option_target_summary():
    targets = option_targets()
    return {
        "count": len(targets),
        "ids": sorted(str(row.get("id")) for row in targets),
        "expiries": sorted({str(row.get("options_expiry_ts")) for row in targets}),
        "contracts": sorted(int(row.get("options_contract")) for row in targets if row.get("options_contract") is not None),
    }


def chain_expiries(service=None):
    service = service or manager_service()
    return (service.get("status", {}).get("chain") or {}).get("expiries", [])


def pod_snapshot():
    body = kc_json("get", "pods", "-o", "json")
    snapshot = {}
    for pod in body.get("items", []):
        name = pod["metadata"]["name"]
        statuses = pod.get("status", {}).get("containerStatuses") or []
        restarts = sum(int(item.get("restartCount", 0)) for item in statuses)
        snapshot[name] = {
            "uid": pod["metadata"].get("uid", ""),
            "restarts": restarts,
            "phase": pod.get("status", {}).get("phase", ""),
        }
    return snapshot


def compare_pods(before: dict, after: dict, label: str) -> None:
    missing = []
    changed = []
    for name, expected in before.items():
        actual = after.get(name)
        if actual is None:
            missing.append(name)
        elif actual["uid"] != expected["uid"] or actual["restarts"] != expected["restarts"]:
            changed.append((name, expected, actual))
    if missing or changed:
        die(f"{label}: pre-existing pods changed: missing={missing[:5]} changed={changed[:5]}")
    ok(f"{label}: {len(before)} pre-existing pods kept UID and restart count")


def wait_for(label: str, timeout: int, predicate):
    deadline = time.time() + timeout
    last = None
    while time.time() < deadline:
        try:
            value = predicate()
            if value:
                ok(label)
                return value
        except Exception as error:  # noqa: BLE001 - script reports the last poll error
            last = error
        time.sleep(2)
    detail = f" (last error: {last})" if last else ""
    die(f"{label} timed out after {timeout}s{detail}")


def resource_names(kind: str, date: str):
    body = kc_json("get", kind, "-o", "json")
    names = []
    for item in body.get("items", []):
        name = item["metadata"]["name"]
        if date in name:
            names.append(name)
    return sorted(names)


def worker_config_contains(contracts: set[int]) -> tuple[bool, bool]:
    config = kc_json("get", "configmap", f"{SERVICE}-workers", "-o", "json")
    data = config.get("data", {})
    in_workers = False
    workers = json.loads(data.get("workers.json", "{}")).get("workers", [])
    for worker in workers:
        args = worker.get("args", [])
        for index, value in enumerate(args[:-1]):
            if value == "--contract" and str(args[index + 1]).isdigit():
                if int(args[index + 1]) in contracts:
                    in_workers = True
    in_expiry = False
    for key, raw in data.items():
        if key.startswith("expiry-") and key.endswith(".json"):
            rows = json.loads(raw).get("contracts", [])
            for row in rows:
                if int(row.get("contract", -1)) in contracts:
                    in_expiry = True
    return in_workers, in_expiry


def cm_targets_contains(cm_name: str, key: str, contracts: set[int]) -> bool:
    config = kc_json("get", "configmap", cm_name, "-o", "json")
    raw = config.get("data", {}).get(key, "{}")
    rows = json.loads(raw).get("targets", [])
    for row in rows:
        values = [row.get("contract"), row.get("optionsContract"), row.get("target"), row.get("optionsTarget")]
        for value in values:
            try:
                if value is not None and int(value) in contracts:
                    return True
            except (TypeError, ValueError):
                continue
    return False


def worker_supervisor_processes():
    pods = kc_json(
        "get",
        "pods",
        "-l",
        f"app.kubernetes.io/name=match-options-ledger,matching.io/option-role=workers,matching.io/option-ledger-service={SERVICE}",
        "-o",
        "json",
    ).get("items", [])
    if not pods:
        return None, None
    pod = pods[0]["metadata"]["name"]
    proc = kc(
        "exec",
        pod,
        "-c",
        "workers",
        "--",
        "curl",
        "-sS",
        "-m",
        "5",
        "http://127.0.0.1:9090/processes",
        check=False,
    )
    if proc.returncode != 0:
        return pod, None
    return pod, json.loads(proc.stdout)


def processes_reference(processes: dict, contracts: set[int]) -> bool:
    for collection in ("desired", "running"):
        for worker in processes.get(collection, []) or []:
            args = worker.get("args", [])
            for index, value in enumerate(args[:-1]):
                if value == "--contract" and str(args[index + 1]).isdigit():
                    if int(args[index + 1]) in contracts:
                        return True
    return False


def save_state(state: dict) -> None:
    tmp = STATE.with_suffix(".tmp")
    tmp.write_text(json.dumps(state, indent=2, sort_keys=True))
    tmp.replace(STATE)


def baseline_state() -> dict:
    service = manager_service()
    if not service.get("spec", {}).get("listing"):
        die(f"{SERVICE} has no spec.listing policy")
    listing = service["spec"]["listing"]
    if listing.get("enabled", False):
        die(f"{SERVICE} listing.enabled is true; run this drill against the single-chain baseline")
    expiries = chain_expiries(service)
    names = {entry["expiry"] for entry in expiries}
    if names != {"qqq-261225"}:
        die(f"expected baseline expiry qqq-261225 only, found {sorted(names)}")
    return {
        "createdAt": int(time.time()),
        "phase": "baseline",
        "service": service["name"],
        "namespace": service.get("namespace", NS),
        "originalListing": copy.deepcopy(listing),
        "originalContracts": copy.deepcopy(service["spec"]["contracts"]),
        "baselineChain": copy.deepcopy(expiries),
        "baselineTargets": option_target_summary(),
        "baselinePods": pod_snapshot(),
        "baselineMdrCount": len(kc_json("get", "marketdataregistrations", "-o", "json").get("items", [])),
    }


def wait_baseline(timeout: int = TIMEOUT) -> None:
    def ready():
        service = manager_service()
        expiries = chain_expiries(service)
        names = sorted(entry["expiry"] for entry in expiries)
        if names != ["qqq-261225"]:
            return False
        entry = expiries[0]
        return entry.get("contracts") == 20 and entry.get("ready") == 20

    wait_for("baseline chain qqq-261225 20/20 ready", timeout, ready)

    def targets_back():
        targets = option_target_summary()
        return targets["count"] == 20 and targets["contracts"] == list(range(1, 21))

    wait_for("BFF options targets back to 20 static contracts", timeout, targets_back)


def restore_listing(state: dict, *, close_date: str | None = None) -> None:
    close_dates = {close_date} if close_date else set()
    baseline_expiries = {entry["expiry"] for entry in state.get("baselineChain", [])}
    if baseline_expiries:
        try:
            for entry in chain_expiries():
                if entry.get("expiry") not in baseline_expiries:
                    close_dates.add(entry["expiry"].rsplit("-", 1)[-1])
            for item in kc_json("get", "optionexpiries", "-o", "json").get("items", []):
                labels = item.get("metadata", {}).get("labels") or {}
                name = item["metadata"]["name"]
                if (
                    labels.get("matching.io/options-chain") == SERVICE
                    and name not in baseline_expiries
                ):
                    close_dates.add(name.rsplit("-", 1)[-1])
        except Exception as error:  # noqa: BLE001 - restore is best effort during failure
            print(f"warn discovering staged date: {error}", file=sys.stderr)
    for date in sorted(close_dates):
        try:
            http_json(
                "POST",
                f"/api/v1/option-ledger-services/{SERVICE}/chains/{date}/close",
                {"confirm": date},
            )
            ok(f"close requested for date {date}")
        except Exception as error:  # noqa: BLE001 - restore is best effort during failure
            print(f"warn close {date}: {error}", file=sys.stderr)
    current = manager_service()
    restored = copy.deepcopy(current)
    listing = copy.deepcopy(state["originalListing"])
    current_retired = list((current.get("spec", {}).get("listing") or {}).get("retiredDates", []))
    retired = sorted(set(listing.get("retiredDates", [])) | set(current_retired) | close_dates)
    if retired:
        listing["retiredDates"] = retired
    restored["spec"]["listing"] = listing
    restored["spec"]["contracts"] = copy.deepcopy(state["originalContracts"])
    put_service(restored)
    ok("restored original listing policy and static contracts")


def verify_cleanup(target_date: str, contracts: set[int], timeout: int = TIMEOUT) -> None:
    def no_generated_resources():
        for kind in ("optionexpiries", "optionseries", "tradingsymbols", "symboldeployments", "symbolroutes"):
            names = resource_names(kind, target_date)
            if names:
                return False
        shard = f"quick-options-{target_date}"
        proc = kc("get", "symbolshard", shard, check=False)
        if proc.returncode == 0:
            return False
        return True

    wait_for(f"generated CRs and shard for {target_date} removed", timeout, no_generated_resources)

    def no_workload():
        shard = f"quick-options-{target_date}"
        if kc("get", "statefulset", shard, check=False).returncode == 0:
            return False
        pods = kc_json("get", "pods", "-o", "json").get("items", [])
        return not any(shard in pod["metadata"]["name"] for pod in pods)

    wait_for(f"per-date StatefulSet/pods for {target_date} removed", timeout, no_workload)

    def worker_config_clean():
        in_workers, in_expiry = worker_config_contains(contracts)
        return not in_workers and not in_expiry

    wait_for("worker supervisor ConfigMap no longer carries retired contracts", timeout, worker_config_clean)

    def targets_clean():
        if cm_targets_contains(f"{SERVICE}-targets", "targets.json", contracts):
            return False
        if cm_targets_contains(ORDER_TARGETS_CM, "options-targets.json", contracts):
            return False
        return True

    wait_for("dispatcher/ingestor and BFF option target ConfigMaps are clean", timeout, targets_clean)

    def processes_clean():
        pod, processes = worker_supervisor_processes()
        if processes is None:
            return False
        return not processes_reference(processes, contracts)

    wait_for("worker supervisor processes no longer reference retired contracts", timeout, processes_clean)

    def mdr_clean():
        body = kc_json("get", "marketdataregistrations", "-o", "json")
        for item in body.get("items", []):
            labels = item.get("metadata", {}).get("labels") or {}
            if labels.get("matching.io/option-ledger-service") != SERVICE:
                continue
            contract = labels.get("matching.io/option-contract")
            if contract and contract.isdigit() and int(contract) in contracts:
                return False
        return True

    wait_for("MarketDataRegistration entries for retired contracts removed", timeout, mdr_clean)


def print_status() -> None:
    service = manager_service()
    listing = service.get("spec", {}).get("listing") or {}
    expiries = chain_expiries(service)
    targets = option_target_summary()
    print(
        f"service={SERVICE} listing.enabled={listing.get('enabled')} cadence={listing.get('cadence')} "
        f"expiryWeekday={listing.get('expiryWeekday')} retiredDates={listing.get('retiredDates', [])}"
    )
    print(
        f"contracts={len(service.get('spec', {}).get('contracts', []))} "
        f"targets={targets['count']} BFF expiries={targets['expiries']}"
    )
    for entry in expiries:
        print(
            f"  {entry.get('expiry')} phase={entry.get('phase')} ready={entry.get('ready')}/"
            f"{entry.get('contracts')} expiryTs={entry.get('expiryTs')}"
        )
    for date in listing.get("retiredDates", []):
        leftovers = []
        for kind in (
            "optionexpiries",
            "optionseries",
            "tradingsymbols",
            "symboldeployments",
            "symbolroutes",
            "symbolshards",
        ):
            names = [name for name in resource_names(kind, str(date))]
            if names:
                leftovers.append(f"{kind}={len(names)}")
        if leftovers:
            print(f"  retired {date} leftover resources: {', '.join(leftovers)}")
    pods = pod_snapshot()
    option_pods = [name for name in sorted(pods) if "options" in name or "quick-orders" in name]
    print(f"option/control pods: {len(option_pods)}")


def drill_rotate() -> None:
    if STATE.exists():
        die(f"state file {STATE} exists; run restore first")
    state = baseline_state()
    baseline_chain = state["baselineChain"]
    baseline_expiry_names = {entry["expiry"] for entry in baseline_chain}
    baseline_targets = state["baselineTargets"]
    save_state(state)
    step("staging temporary weekly chain through manager API")
    service = manager_service()
    staged = copy.deepcopy(service)
    listing = staged["spec"]["listing"]
    listing["enabled"] = True
    listing["dryRun"] = False
    listing["cadence"] = "weekly"
    listing["expiryWeekday"] = DRILL_WEEKDAY
    listing["underlying"] = listing.get("underlying") or "qqq"
    listing.setdefault("session", {})["liveExpiries"] = 1
    listing["strike"] = dict(listing.get("strike") or {})
    listing["strike"].update(
        {
            "anchor": "fixed",
            "fixedAnchor": DRILL_ANCHOR,
            "spacing": "5",
            "eachSide": 0,
            "minStrikes": 1,
            "maxStrikes": 1,
        }
    )
    put_service(staged)
    state["phase"] = "staging"
    save_state(state)
    ok("staged listing: enabled=true cadence=weekly liveExpiries=1 one strike")

    def new_expiry():
        expiries = chain_expiries()
        for entry in expiries:
            if entry["expiry"] not in baseline_expiry_names:
                return entry
        return None

    try:
        target = wait_for("new weekly expiry appears in status.chain", TIMEOUT, new_expiry)
        target_expiry = target["expiry"]
        target_date = target_expiry.rsplit("-", 1)[-1]
        target_ts = target.get("expiryTs")
        state.update(
            {
                "phase": "listed",
                "targetDate": target_date,
                "targetExpiry": target_expiry,
                "targetExpiryTs": target_ts,
                "targetContracts": target.get("contracts"),
            }
        )
        save_state(state)
        ok(f"target date {target_date} ({target_expiry})")

        def target_ready():
            entries = chain_expiries()
            entry = next((row for row in entries if row["expiry"] == target_expiry), None)
            if not entry:
                return None
            return entry if entry.get("contracts", 0) > 0 and entry.get("ready") == entry.get("contracts") else None

        ready_entry = wait_for(f"{target_expiry} ready", TIMEOUT, target_ready)
        expected_contracts = int(ready_entry["contracts"])

        def bff_has_target():
            targets = option_target_summary()
            new_ids = [
                row_id
                for row_id in targets["ids"]
                if row_id not in set(baseline_targets["ids"])
            ]
            return targets if len(new_ids) == expected_contracts and str(target_ts) in targets["expiries"] else None

        target_summary = wait_for("BFF exposes the new weekly targets", TIMEOUT, bff_has_target)
        new_target_ids = sorted(set(target_summary["ids"]) - set(baseline_targets["ids"]))
        new_contracts = {
            int(row["options_contract"])
            for row in option_targets()
            if str(row.get("id")) in new_target_ids and row.get("options_contract") is not None
        }
        if not new_contracts:
            die("could not resolve new contract ids from BFF targets")
        state["targetContracts"] = sorted(new_contracts)
        save_state(state)
        ok(f"new targets={new_target_ids} contracts={sorted(new_contracts)}")

        def shard_ready():
            shard = f"quick-options-{target_date}"
            body = kc_json("get", "statefulset", shard, "-o", "json")
            ready = int(body.get("status", {}).get("readyReplicas") or 0)
            replicas = int(body.get("spec", {}).get("replicas") or 0)
            return replicas > 0 and ready >= replicas

        wait_for(f"per-date shard quick-options-{target_date} ready", TIMEOUT, shard_ready)

        in_workers, in_expiry = worker_config_contains(new_contracts)
        if not (in_workers and in_expiry):
            die(f"worker ConfigMap did not pick up new contracts {sorted(new_contracts)}")
        ok("worker ConfigMap picked up new expiry/risk children")

        compare_pods(state["baselinePods"], pod_snapshot(), "after weekly listing")

        step("disable the planner before closing so no replacement date is scheduled")
        paused = manager_service()
        paused["spec"]["listing"]["enabled"] = False
        put_service(paused)
        ok("listing.enabled=false while the target date is still active")
        state["phase"] = "planner-paused"
        save_state(state)

        step(f"administratively close {target_expiry} through manager API")
        closed = http_json(
            "POST",
            f"/api/v1/option-ledger-services/{SERVICE}/chains/{target_date}/close",
            {"confirm": target_date},
        )["close"]
        ok(
            f"close accepted: removedBindings={closed.get('removedBindings')} "
            f"disabledDeployments={closed.get('disabledDeployments')} disabledRoutes={closed.get('disabledRoutes')}"
        )
        removed = int(closed.get("removedBindings") or 0)
        if removed not in (0, len(new_contracts)):
            die(f"close removed an unexpected number of bindings: {closed}")
        state["phase"] = "closed"
        save_state(state)

        wait_for(
            "status.chain returns to baseline expiries",
            TIMEOUT,
            lambda: sorted(entry["expiry"] for entry in chain_expiries()) == ["qqq-261225"],
        )

        def bff_clean():
            targets = option_target_summary()
            return targets["count"] == baseline_targets["count"] and str(target_ts) not in targets["expiries"]

        wait_for("BFF options targets return to baseline", TIMEOUT, bff_clean)
        if any(
            str(entry.get("expiry")) == target_expiry
            for entry in kc_json("get", "optionexpiries", "-o", "json").get("items", [])
        ):
            die(f"OptionExpiry {target_expiry} still exists after cleanup")
        verify_cleanup(target_date, new_contracts)
        mkdr = len(kc_json("get", "marketdataregistrations", "-o", "json").get("items", []))
        if mkdr != state["baselineMdrCount"]:
            die(f"MarketDataRegistration count changed {state['baselineMdrCount']} -> {mkdr}")
        ok(f"MarketDataRegistration count back to {mkdr}")
        compare_pods(state["baselinePods"], pod_snapshot(), "after administrative cleanup")

        step("restore original single-chain listing policy")
        restore_listing(state)
        wait_baseline(TIMEOUT)
        compare_pods(state["baselinePods"], pod_snapshot(), "after policy restore")
        state["phase"] = "complete"
        save_state(state)
        STATE.unlink(missing_ok=True)
        ok(f"weekly rotation drill passed for {target_expiry}; baseline restored")
    except BaseException:
        print("drill failed; attempting automatic restore", file=sys.stderr)
        try:
            restore_listing(state, close_date=state.get("targetDate"))
            if state.get("targetDate"):
                raw_contracts = state.get("targetContracts")
                contracts = (
                    {int(value) for value in raw_contracts}
                    if isinstance(raw_contracts, list)
                    else set()
                )
                if contracts:
                    verify_cleanup(state["targetDate"], contracts)
            wait_baseline(TIMEOUT)
            STATE.unlink(missing_ok=True)
            print("automatic restore completed", file=sys.stderr)
        except Exception as restore_error:  # noqa: BLE001
            print(
                f"automatic restore failed: {restore_error}; state kept at {STATE} (run restore)",
                file=sys.stderr,
            )
        raise


def drill_restore() -> None:
    if not STATE.exists():
        die(f"no state file at {STATE}")
    state = json.loads(STATE.read_text())
    step("restoring from saved drill state")
    listing = state.get("originalListing", {})
    target_date = state.get("targetDate")
    if not target_date:
        # Find a retirement entry not present in the original listing.
        current = manager_service()
        original_retired = set(listing.get("retiredDates", []))
        current_retired = set((current.get("spec", {}).get("listing") or {}).get("retiredDates", []))
        added = sorted(current_retired - original_retired)
        if added:
            target_date = added[-1]
    restore_listing(state, close_date=target_date)
    if target_date:
        contracts = set(int(value) for value in state.get("targetContracts", []))
        if contracts:
            verify_cleanup(target_date, contracts)
    wait_baseline(TIMEOUT)
    compare_pods(state.get("baselinePods", {}), pod_snapshot(), "after restore")
    STATE.unlink(missing_ok=True)
    ok("restored baseline")


def drill_verify() -> None:
    step("verify baseline and retired-date cleanup")
    wait_baseline(15)
    service = manager_service()
    listing = service.get("spec", {}).get("listing") or {}
    if listing.get("enabled"):
        die("listing.enabled should be false on the baseline")
    retired = [str(date) for date in listing.get("retiredDates", [])]
    leaks = []
    for date in retired:
        for kind in (
            "optionexpiries",
            "optionseries",
            "tradingsymbols",
            "symboldeployments",
            "symbolroutes",
        ):
            names = resource_names(kind, date)
            if names:
                leaks.append(f"{date}:{kind}={len(names)}")
        shard = f"quick-options-{date}"
        if kc("get", "symbolshard", shard, check=False).returncode == 0:
            leaks.append(f"{date}:symbolshard")
        if kc("get", "statefulset", shard, check=False).returncode == 0:
            leaks.append(f"{date}:statefulset")
        pods = kc_json("get", "pods", "-o", "json").get("items", [])
        if any(shard in pod["metadata"]["name"] for pod in pods):
            leaks.append(f"{date}:pods")
    if leaks:
        die(f"retired-date leftover resources: {leaks}")
    ok(f"all {len(retired)} retired dates have no generated CRs/shard")
    pods = pod_snapshot()
    option_pods = [name for name in sorted(pods) if "options" in name or "quick-orders" in name]
    print(f"option-related pods: {', '.join(option_pods)}")
    ok("weekly drill verify passed")


def main() -> None:
    phase = sys.argv[1] if len(sys.argv) > 1 else "status"
    try:
        if phase == "status":
            print_status()
        elif phase == "rotate":
            drill_rotate()
        elif phase == "restore":
            drill_restore()
        elif phase == "verify":
            drill_verify()
        else:
            die("usage: options-weekly-rotation-drill.sh [status|rotate|restore|verify]")
    except DrillError as error:
        print(f"fail {error}", file=sys.stderr, flush=True)
        raise SystemExit(1)


if __name__ == "__main__":
    main()
PY
