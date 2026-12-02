#!/usr/bin/env python3
"""Cancel every resting and parked order on one or more engine endpoints.

This is a migration helper for enabling ledger enforcement on an engine whose
book predates intents: the ledger ingestor starts at the engine tail after the
cleanup, so legacy fill events can never reach an unknown sequence.

It uses the engine's public JSON API (`/read` and `/write_batch`) and is
intentionally independent of the order-system BFF.

Direct addresses:

    python3 scripts/cancel-engine-orders.py --engine 127.0.0.1:22101

Engine pods bind their HTTP listener to the pod IP rather than 0.0.0.0, so a
`kubectl port-forward pod/...` cannot reach it. Use `--kube-exec` to run curl
inside the pod instead (namespace defaults to `match-eu-1`):

    python3 scripts/cancel-engine-orders.py \
      --kube-exec fx-eu-01-1:eurusd:192.168.194.16:21001 \
      --kube-exec fx-sup-01-1:supervisor:192.168.194.22:21101
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import time
import urllib.error
import urllib.request

BATCH = 128


class Target:
    def __init__(
        self,
        label: str,
        kube_exec: tuple[str, str, str, int] | None,
        namespace: str = "match-eu-1",
    ):
        self.label = label
        self.kube_exec = kube_exec
        self.namespace = namespace

    def post(self, path: str, payload):
        body = json.dumps(payload).encode()
        if self.kube_exec is None:
            request = urllib.request.Request(
                f"http://{self.label}{path}",
                data=body,
                headers={"content-type": "application/json"},
                method="POST",
            )
            with urllib.request.urlopen(request, timeout=120) as response:
                return json.loads(response.read())
        pod, container, address, port = self.kube_exec
        result = subprocess.run(
            [
                "kubectl",
                "-n",
                self.namespace,
                "exec",
                "-i",
                pod,
                "-c",
                container,
                "--",
                "curl",
                "-sS",
                "-m",
                "120",
                "-X",
                "POST",
                f"http://{address}:{port}{path}",
                "-H",
                "content-type: application/json",
                "--data-binary",
                "@-",
            ],
            input=body,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            check=False,
        )
        if result.returncode != 0:
            raise RuntimeError(
                f"{self.label}{path}: kubectl exec failed: "
                f"{result.stderr.decode(errors='replace').strip()}"
            )
        try:
            return json.loads(result.stdout)
        except json.JSONDecodeError as error:
            raise RuntimeError(
                f"{self.label}{path}: invalid response "
                f"{result.stdout[:200]!r}: {error}"
            ) from error

    def read_key(self, key: str):
        result = self.post("/read", key)
        if not isinstance(result, dict) or "Ok" not in result:
            raise RuntimeError(f"{self.label}/read {key}: {result}")
        return json.loads(result["Ok"])

    def cancel_page(self, orders) -> int:
        requests = [
            {
                "Cancel": {
                    "order": order,
                    "client_request_id": f"migration-cancel:{order['sequence']}",
                }
            }
            for order in orders
        ]
        result = self.post("/write_batch", requests)
        if not isinstance(result, dict) or "Ok" not in result:
            raise RuntimeError(f"{self.label}/write_batch: {result}")
        return len(requests)

    def clean(self, max_batches: int, unowned_only: bool) -> tuple[int, int, int]:
        def book() -> list:
            orders = self.read_key("orderbook_orders") + self.read_key(
                "orderbook_stops"
            )
            if unowned_only:
                orders = [order for order in orders if order.get("owner_id") is None]
            return orders

        before = len(book())
        sent = 0
        for _ in range(max_batches):
            orders = book()
            if not orders:
                break
            sent += self.cancel_page(orders[:BATCH])
            time.sleep(0.02)
        after = len(book())
        return before, sent, after


def parse_kube_exec(value: str) -> tuple[str, str, str, int]:
    parts = value.split(":")
    if len(parts) != 4:
        raise argparse.ArgumentTypeError(
            "--kube-exec expects POD:CONTAINER:POD_IP:PORT"
        )
    pod, container, address = parts[0], parts[1], parts[2]
    try:
        port = int(parts[3])
    except ValueError as error:
        raise argparse.ArgumentTypeError(f"invalid port in {value!r}") from error
    if not pod or not container or not address:
        raise argparse.ArgumentTypeError("--kube-exec fields must not be empty")
    return pod, container, address, port


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--engine",
        action="append",
        default=[],
        help="direct host:port HTTP address",
    )
    parser.add_argument(
        "--kube-exec",
        action="append",
        type=parse_kube_exec,
        default=[],
        help="POD:CONTAINER:POD_IP:PORT; run curl inside the pod",
    )
    parser.add_argument("--namespace", default="match-eu-1")
    parser.add_argument("--max-batches", type=int, default=1000)
    parser.add_argument(
        "--unowned",
        action="store_true",
        help="only cancel orders with no owner_id (pre-intent legacy orders)",
    )
    args = parser.parse_args()
    if not args.engine and not args.kube_exec:
        parser.error("one --engine or --kube-exec target is required")

    targets = [Target(address, None, args.namespace) for address in args.engine]
    targets.extend(
        Target(
            f"{pod}/{container}:{address}:{port}",
            (pod, container, address, port),
            args.namespace,
        )
        for pod, container, address, port in args.kube_exec
    )
    for target in targets:
        try:
            before, sent, after = target.clean(args.max_batches, args.unowned)
        except (urllib.error.URLError, RuntimeError, TimeoutError) as error:
            print(f"{target.label}: {error}", file=sys.stderr)
            return 1
        print(f"{target.label}: before={before} cancelled={sent} remaining={after}")
        if after:
            print(
                f"{target.label}: still has {after} orders; increase --max-batches",
                file=sys.stderr,
            )
            return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
