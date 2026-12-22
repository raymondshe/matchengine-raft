#!/usr/bin/env python3
"""Raft edge-case acceptance evidence runner (#26).

Runs the 20 cases from docs/RAFT_EDGE_CASE_TEST_MATRIX.md:

  * each case in isolation (`--exact --test-threads=1`), including the
    feature-gated E19 async-WAL case (`--features async-wal`);
  * P1 cases E06-E12 ten times each, collecting the `E## recovery_ms=...`
    informational markers printed by the tests and reporting p50/p99;
  * the full cluster suite with `--test-threads=4` for the concurrent gate.

The script is read-only with respect to the repository and leaves no
processes behind on success (individual tests own their cleanup).
"""

from __future__ import annotations

import argparse
import math
import re
import subprocess
import sys
import time
from dataclasses import dataclass
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = "match_engine/Cargo.toml"
BASE_CMD = ["cargo", "test", "--manifest-path", MANIFEST, "--test", "cluster"]


@dataclass(frozen=True)
class EdgeCase:
    case: str
    tests: tuple[str, ...]
    features: tuple[str, ...] = ()


CASES: tuple[EdgeCase, ...] = (
    EdgeCase("E01", ("test_quorum::quorum_loss_rejects_writes_and_recovers_without_divergence",)),
    EdgeCase(
        "E02",
        (
            "test_partition::restarted_former_leader_with_stale_log_cannot_disrupt_quorum",
            "test_partition::live_partitioned_leader_heals_without_a_term_bump_and_loses_uncommitted_write",
        ),
    ),
    EdgeCase("E03", ("test_log_reversion::automatic_reversion_watcher_repairs_a_truncated_follower_tail",)),
    EdgeCase("E04", ("test_storage::a_middle_index_gap_truncates_to_the_valid_prefix",)),
    EdgeCase("E05", ("test_membership::interrupted_membership_change_converges_to_a_valid_config",)),
    EdgeCase(
        "E06",
        (
            "test_min_voters::no_fsync_requires_four_voters",
            "test_min_voters::live_no_fsync_cluster_rejects_shrink_below_four_voters",
        ),
    ),
    EdgeCase("E07", ("test_leadership::leader_transfer_under_sustained_write_load",)),
    EdgeCase("E08", ("test_read_policy::stale_lease_falls_back_to_read_index",)),
    EdgeCase("E09", ("test_snapshot::snapshot_install_preserves_a_followers_event_cursor_contract",)),
    EdgeCase("E10", ("test_concurrent::concurrent_writes_across_failover_have_no_loss_or_duplicates",)),
    EdgeCase("E11", ("test_failure::fsync_failure_at_the_commit_marker_is_fatal_without_a_false_ack",)),
    EdgeCase("E12", ("test_snapshot::cancelled_snapshot_install_removes_staging_and_retry_succeeds",)),
    EdgeCase("E13", ("test_quorum::five_voters_survive_two_then_lose_quorum_and_recover",)),
    EdgeCase(
        "E14",
        (
            "test_determinism::identical_order_stream_yields_identical_event_tapes_after_failover_snapshot_and_truncation",
        ),
    ),
    EdgeCase("E15", ("test_determinism::day_close_across_a_leadership_transfer_expires_once_everywhere",)),
    EdgeCase("E16", ("test_transport::grpc_statuses_map_to_raft_errors_and_recover",)),
    EdgeCase(
        "E17",
        (
            "test_client::exhausted_leader_discovery_returns_a_typed_error",
            "test_client::follower_linearizable_read_auto_forwards_to_the_leader",
        ),
    ),
    EdgeCase("E18", ("test_membership::two_concurrent_learners_catch_up_and_promote_one_at_a_time",)),
    EdgeCase(
        "E19",
        ("test_async_wal::async_wal_pending_tail_is_not_resurrected_and_truncate_flushes_pending",),
        ("async-wal",),
    ),
    EdgeCase(
        "E20",
        (
            "test_quorum::whole_cluster_restart_with_unsynced_tails_converges_to_one_history",
            "test_quorum::whole_cluster_process_grid_kill_and_restart_with_unsynced_tail_converges",
        ),
    ),
)

P1_CASES: dict[str, str] = {
    "E06": "test_min_voters::live_no_fsync_cluster_rejects_shrink_below_four_voters",
    "E07": "test_leadership::leader_transfer_under_sustained_write_load",
    "E08": "test_read_policy::stale_lease_falls_back_to_read_index",
    "E09": "test_snapshot::snapshot_install_preserves_a_followers_event_cursor_contract",
    "E10": "test_concurrent::concurrent_writes_across_failover_have_no_loss_or_duplicates",
    "E11": "test_failure::fsync_failure_at_the_commit_marker_is_fatal_without_a_false_ack",
    "E12": "test_snapshot::cancelled_snapshot_install_removes_staging_and_retry_succeeds",
}

MARKER_RE = re.compile(r"\b(E0[6-9]|E1[0-2]) recovery_ms=([0-9]+(?:\.[0-9]+)?)")


def run(cmd: list[str], timeout: int = 300) -> tuple[int, str, float]:
    started = time.monotonic()
    try:
        proc = subprocess.run(
            cmd,
            cwd=ROOT,
            stdout=subprocess.PIPE,
            stderr=subprocess.STDOUT,
            text=True,
            timeout=timeout,
            check=False,
        )
        return proc.returncode, proc.stdout, time.monotonic() - started
    except subprocess.TimeoutExpired as exc:
        output = exc.stdout or ""
        if isinstance(output, bytes):
            output = output.decode(errors="replace")
        return 124, f"{output}\nTIMEOUT after {timeout}s", time.monotonic() - started


def cargo_test(
    tests: list[str], features: tuple[str, ...] = (), extra: list[str] | None = None
) -> list[str]:
    cmd = list(BASE_CMD)
    for feature in features:
        cmd.extend(["--features", feature])
    cmd.extend(extra or [])
    return cmd


def exact_test_command(test: str, features: tuple[str, ...] = (), threads: int = 1) -> list[str]:
    return [
        *cargo_test([]),
        *sum((["--features", f] for f in features), []),
        test,
        "--",
        "--exact",
        "--nocapture",
        f"--test-threads={threads}",
    ]


def show_failure(label: str, code: int, output: str) -> None:
    print(f"FAIL {label} (exit {code})")
    lines = output.splitlines()
    tail = "\n".join(lines[-160:])
    print(tail, file=sys.stderr)


def percentile(sorted_values: list[float], p: float) -> float:
    if not sorted_values:
        return float("nan")
    if len(sorted_values) == 1:
        return sorted_values[0]
    rank = (len(sorted_values) - 1) * p
    lower = math.floor(rank)
    upper = math.ceil(rank)
    if lower == upper:
        return sorted_values[lower]
    weight = rank - lower
    return sorted_values[lower] * (1 - weight) + sorted_values[upper] * weight


def run_isolated(selected: set[str] | None) -> bool:
    print("== Isolated edge-case runs (one test at a time) ==")
    ok = True
    rows: list[tuple[str, str, float, str]] = []
    for edge in CASES:
        if selected and edge.case not in selected:
            continue
        for test in edge.tests:
            code, output, elapsed = run(exact_test_command(test, edge.features), timeout=360)
            status = "PASS" if code == 0 else "FAIL"
            rows.append((edge.case, test, elapsed, status))
            print(f"{edge.case} {status} {elapsed:6.1f}s {test}")
            if code != 0:
                ok = False
                show_failure(f"{edge.case} {test}", code, output)
    print("\nIsolated summary:")
    print(f"{'Case':<5} {'Result':<6} {'Wall(s)':>8}  Test")
    for case, test, elapsed, status in rows:
        print(f"{case:<5} {status:<6} {elapsed:8.2f}  {test}")
    return ok


def run_feature_repeat_gate() -> bool:
    case = next(item for item in CASES if item.case == "E19")
    test = case.tests[0]
    print("\n== E19 async-WAL feature-gated run ==")
    ok = True
    # Both isolated and under the required four-thread gate.
    for threads in (1, 4):
        cmd = exact_test_command(test, case.features, threads)
        code, output, elapsed = run(cmd, timeout=360)
        status = "PASS" if code == 0 else "FAIL"
        print(f"E19 {status} threads={threads} {elapsed:6.1f}s {test}")
        if code != 0:
            ok = False
            show_failure(f"E19 threads={threads}", code, output)
    print("E19 feature-gated test result:", "PASS" if ok else "FAIL")
    return ok


def run_parallel(selected: set[str] | None) -> bool:
    print("\n== Concurrent cluster suite (--test-threads=4) ==")
    if selected:
        # Targeted parallel runs are not the acceptance gate; run the full
        # default cluster suite only when no case filter was supplied.
        print("skipped full parallel suite because --cases was supplied")
        return True
    cmd = [*BASE_CMD, "--", "--test-threads=4"]
    code, output, elapsed = run(cmd, timeout=900)
    status = "PASS" if code == 0 else "FAIL"
    print(f"cluster suite {status} {elapsed:6.1f}s")
    if code != 0:
        show_failure("cluster suite --test-threads=4", code, output)
    return code == 0


def run_repeats(repeat: int, selected: set[str] | None) -> bool:
    print(f"== P1 ten-repeat recovery evidence (--repeat {repeat}) ==")
    ok = True
    results: dict[str, list[float]] = {}
    for case, test in P1_CASES.items():
        if selected and case not in selected:
            continue
        samples: list[float] = []
        failed = False
        for index in range(1, repeat + 1):
            code, output, _elapsed = run(exact_test_command(test), timeout=360)
            marker = MARKER_RE.search(output)
            if code != 0:
                ok = False
                failed = True
                show_failure(f"{case} repeat {index}/{repeat}", code, output)
                break
            if not marker:
                ok = False
                failed = True
                print(
                    f"FAIL {case} repeat {index}/{repeat}: missing '{case} recovery_ms=' marker",
                    file=sys.stderr,
                )
                show_failure(f"{case} repeat {index}/{repeat}", code, output)
                break
            if marker.group(1) != case:
                ok = False
                failed = True
                print(
                    f"FAIL {case} repeat {index}/{repeat}: unexpected marker {marker.group(1)}",
                    file=sys.stderr,
                )
                break
            samples.append(float(marker.group(2)))
            print(f"{case} run {index:2d}/{repeat}: recovery_ms={samples[-1]:.3f}")
        if not failed:
            results[case] = samples

    print("\nP1 recovery summary (informational, linear-interpolated percentiles):")
    print(f"{'Case':<5} {'n':>3} {'p50(ms)':>10} {'p99(ms)':>10} {'min(ms)':>10} {'max(ms)':>10}")
    for case, samples in results.items():
        ordered = sorted(samples)
        print(
            f"{case:<5} {len(samples):>3} {percentile(ordered, 0.50):>10.3f} "
            f"{percentile(ordered, 0.99):>10.3f} {ordered[0]:>10.3f} {ordered[-1]:>10.3f}"
        )
    return ok


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--mode",
        choices=("all", "isolated", "repeat", "parallel", "feature"),
        default="all",
        help="which acceptance stage(s) to run (default: all)",
    )
    parser.add_argument("--repeat", type=int, default=10, help="P1 repeat count (default: 10)")
    parser.add_argument(
        "--cases",
        default="",
        help="comma-separated edge-case IDs for isolated/repeat filtering (e.g. E02,E06)",
    )
    args = parser.parse_args()
    selected = {item.strip().upper() for item in args.cases.split(",") if item.strip()} or None

    stages: list[str] = ["isolated", "repeat", "parallel", "feature"] if args.mode == "all" else [args.mode]
    ok = True
    for stage in stages:
        if stage == "isolated":
            ok = run_isolated(selected) and ok
        elif stage == "repeat":
            ok = run_repeats(args.repeat, selected) and ok
        elif stage == "parallel":
            ok = run_parallel(selected) and ok
        elif stage == "feature":
            if selected and "E19" not in selected:
                continue
            ok = run_feature_repeat_gate() and ok
    print("\nRAFT edge acceptance:", "PASS" if ok else "FAIL")
    return 0 if ok else 1


if __name__ == "__main__":
    sys.exit(main())
