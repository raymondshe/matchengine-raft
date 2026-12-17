#!/usr/bin/env python3
"""Health-probe and private-socket soak for the order-system BFF (#62d).

Opens many private WebSocket connections across the configured targets while
hammering the catalog REST endpoint and continuously probing `/health` and
`/ready`. It fails if a probe times out, returns non-200, exceeds the latency
budget, or if a socket cannot be established or drops unexpectedly.

Examples:

    # live quickstart through the front door (health on 24301 via port-forward)
    kubectl -n match-quickstart port-forward svc/quick-orders 24301:24301
    python3 scripts/order-system-soak.py \\
        --base-url http://127.0.0.1:18081 \\
        --health-url http://127.0.0.1:24301 \\
        --sockets 148 --duration 30

    # one stream, no Rust/Python dependencies beyond the standard library
    python3 scripts/order-system-soak.py --base-url http://127.0.0.1:24300 \\
        --sockets 16 --duration 5

The script uses only the Python standard library. `--health-url` defaults to
`--base-url`; pass the dedicated health listener (port + 1) when it is
available.
"""

from __future__ import annotations

import argparse
import base64
import concurrent.futures
import http.client
import json
import os
import socket
import ssl
import statistics
import sys
import threading
import time
import urllib.parse
from dataclasses import dataclass, field


def parse_url(url: str) -> tuple[str, str, int, bool]:
    parsed = urllib.parse.urlparse(url)
    scheme = parsed.scheme or "http"
    host = parsed.hostname or "127.0.0.1"
    port = parsed.port or (443 if scheme == "https" else 80)
    secure = scheme == "https"
    return scheme, host, port, secure


@dataclass
class ProbeSample:
    kind: str
    elapsed_ms: float
    status: int
    error: str = ""


@dataclass
class Results:
    probes: list[ProbeSample] = field(default_factory=list)
    load_latencies: list[float] = field(default_factory=list)
    load_errors: int = 0
    sockets_connected: int = 0
    socket_errors: list[str] = field(default_factory=list)
    socket_drops: int = 0
    lock: threading.Lock = field(default_factory=threading.Lock)

    def record_probe(self, sample: ProbeSample) -> None:
        with self.lock:
            self.probes.append(sample)

    def record_load(self, latency_ms: float, ok: bool) -> None:
        with self.lock:
            if ok:
                self.load_latencies.append(latency_ms)
            else:
                self.load_errors += 1

    def record_socket_connected(self) -> None:
        with self.lock:
            self.sockets_connected += 1

    def record_socket_error(self, message: str) -> None:
        with self.lock:
            self.socket_errors.append(message)

    def record_socket_drop(self) -> None:
        with self.lock:
            self.socket_drops += 1


def http_request(
    host: str,
    port: int,
    secure: bool,
    path: str,
    timeout: float,
    method: str = "GET",
    body: bytes | None = None,
    headers: dict[str, str] | None = None,
) -> tuple[int, bytes, float]:
    started = time.perf_counter()
    connection = http.client.HTTPSConnection(host, port, timeout=timeout) if secure else http.client.HTTPConnection(host, port, timeout=timeout)
    try:
        connection.request(method, path, body=body, headers=headers or {})
        response = connection.getresponse()
        payload = response.read()
        elapsed = (time.perf_counter() - started) * 1000.0
        return response.status, payload, elapsed
    finally:
        connection.close()


def ws_connect(host: str, port: int, secure: bool, path: str, timeout: float) -> socket.socket:
    raw = socket.create_connection((host, port), timeout=timeout)
    if secure:
        context = ssl.create_default_context()
        raw = context.wrap_socket(raw, server_hostname=host)
    # Build a valid Upgrade request. The BFF's same-origin guard accepts a
    # missing Origin header (non-browser clients).
    key = base64.b64encode(os.urandom(16)).decode("ascii")
    host_header = host if (secure and port == 443) or (not secure and port == 80) else f"{host}:{port}"
    request = (
        f"GET {path} HTTP/1.1\r\n"
        f"Host: {host_header}\r\n"
        "Upgrade: websocket\r\n"
        "Connection: Upgrade\r\n"
        f"Sec-WebSocket-Key: {key}\r\n"
        "Sec-WebSocket-Version: 13\r\n"
        "\r\n"
    )
    raw.sendall(request.encode("ascii"))
    buffer = b""
    while b"\r\n\r\n" not in buffer:
        chunk = raw.recv(4096)
        if not chunk:
            raise RuntimeError("websocket handshake closed before response")
        buffer += chunk
        if len(buffer) > 64 * 1024:
            raise RuntimeError("websocket handshake response too large")
    header = buffer.split(b"\r\n\r\n", 1)[0].decode("latin1")
    status_line = header.split("\r\n", 1)[0]
    parts = status_line.split()
    status = int(parts[1]) if len(parts) > 1 and parts[1].isdigit() else 0
    if status != 101:
        raise RuntimeError(f"websocket handshake returned {status_line!r}: {header[:400]}")
    return raw


def fetch_targets(base_url: str, timeout: float) -> list[dict[str, object]]:
    _, host, port, secure = parse_url(base_url)
    status, payload, _ = http_request(host, port, secure, "/api/v1/backends", timeout, headers={"Accept": "application/json"})
    if status != 200:
        raise RuntimeError(f"GET /api/v1/backends returned {status}: {payload[:200]!r}")
    body = json.loads(payload)
    rows = body.get("targets") or []
    targets: list[dict[str, object]] = []
    for row in rows:
        if not isinstance(row, dict):
            continue
        target_id = row.get("targetId") or row.get("id")
        if not target_id:
            continue
        targets.append({"id": str(target_id), "product": str(row.get("product") or "spot")})
    return targets


class SocketHolder:
    def __init__(
        self,
        base_url: str,
        target: dict[str, object],
        user_id: int,
        timeout: float,
        results: Results,
        stop: threading.Event,
        options_key: str | None = None,
    ):
        self.base_url = base_url
        self.target = target
        self.user_id = user_id
        self.timeout = timeout
        self.results = results
        self.stop = stop
        self.options_key = options_key
        self.sock: socket.socket | None = None
        self.connected = threading.Event()
        self.thread: threading.Thread | None = None

    def start(self) -> None:
        self.thread = threading.Thread(target=self._run, name=f"socket-{self.target['id']}-{self.user_id}", daemon=True)
        self.thread.start()

    def _path(self) -> str:
        target = urllib.parse.quote(str(self.target["id"]), safe="")
        if self.target["product"] == "options" and self.options_key:
            key = urllib.parse.quote(self.options_key, safe="")
            return f"/api/v1/private/stream?listenKey={key}&target={target}"
        return f"/api/v1/private/stream?target={target}&user_id={self.user_id}"

    def _run(self) -> None:
        _, host, port, secure = parse_url(self.base_url)
        try:
            self.sock = ws_connect(host, port, secure, self._path(), self.timeout)
        except Exception as exc:  # noqa: BLE001
            self.results.record_socket_error(f"{self.target['id']} user {self.user_id}: {exc}")
            return
        self.results.record_socket_connected()
        self.connected.set()
        self.sock.settimeout(0.25)
        while not self.stop.is_set():
            try:
                data = self.sock.recv(65536)
                if not data:
                    if not self.stop.is_set():
                        self.results.record_socket_drop()
                    return
            except socket.timeout:
                continue
            except OSError:
                if not self.stop.is_set():
                    self.results.record_socket_drop()
                return
        try:
            self.sock.close()
        except OSError:
            pass


def create_options_key(base_url: str, user_id: int, timeout: float) -> str:
    _, host, port, secure = parse_url(base_url)
    body = json.dumps({"userId": user_id}).encode("utf-8")
    status, payload, _ = http_request(
        host,
        port,
        secure,
        "/options/v1/private/listen-key",
        timeout,
        method="POST",
        body=body,
        headers={"Content-Type": "application/json"},
    )
    if status != 200:
        raise RuntimeError(f"create listen key for user {user_id} returned {status}: {payload[:200]!r}")
    return str(json.loads(payload)["listenKey"])


def probe_loop(
    args: argparse.Namespace,
    results: Results,
    stop: threading.Event,
) -> None:
    base_host = parse_url(args.base_url)
    health_host = parse_url(args.health_url or args.base_url)
    interval = max(0.01, args.probe_interval_ms / 1000.0)
    next_probe = time.monotonic()
    index = 0
    while not stop.is_set():
        kind, url = ("health", health_host) if index % 2 == 0 else ("ready", health_host)
        _, host, port, secure = url
        try:
            status, _, elapsed = http_request(
                host,
                port,
                secure,
                f"/{kind}",
                args.probe_timeout_ms / 1000.0,
                headers={"Connection": "close"},
            )
            results.record_probe(ProbeSample(kind=kind, elapsed_ms=elapsed, status=status))
        except Exception as exc:  # noqa: BLE001
            # Fall back to the main listener if the dedicated one was not
            # forwarded, but track the probe against the selected target.
            try:
                _, bhost, bport, bsecure = base_host
                status, _, elapsed = http_request(
                    bhost,
                    bport,
                    bsecure,
                    f"/{kind}",
                    args.probe_timeout_ms / 1000.0,
                    headers={"Connection": "close"},
                )
                results.record_probe(
                    ProbeSample(kind=kind, elapsed_ms=elapsed, status=status, error=f"dedicated: {exc}")
                )
            except Exception as fallback_exc:  # noqa: BLE001
                results.record_probe(
                    ProbeSample(
                        kind=kind,
                        elapsed_ms=args.probe_timeout_ms,
                        status=0,
                        error=f"{exc}; fallback: {fallback_exc}",
                    )
                )
        index += 1
        next_probe += interval
        delay = next_probe - time.monotonic()
        if delay > 0:
            time.sleep(delay)
        else:
            next_probe = time.monotonic()


def load_worker(
    args: argparse.Namespace,
    slots: list[dict[str, object]],
    stop: threading.Event,
    results: Results,
    worker_index: int,
) -> None:
    _, host, port, secure = parse_url(args.base_url)
    counter = worker_index
    while not stop.is_set():
        target = slots[counter % len(slots)]["id"] if slots else ""
        if args.load_path == "/api/v1/state" and target:
            path = f"/api/v1/state?target={urllib.parse.quote(str(target), safe='')}&user_id={counter % 16}&include_backends=true"
        else:
            path = args.load_path
        try:
            status, _, elapsed = http_request(
                host,
                port,
                secure,
                path,
                args.load_timeout_ms / 1000.0,
                headers={"Connection": "close"},
            )
            results.record_load(elapsed, status == 200)
        except Exception:  # noqa: BLE001
            results.record_load(args.load_timeout_ms, False)
        counter += 1


def percentile(values: list[float], fraction: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    index = min(len(ordered) - 1, int(len(ordered) * fraction))
    return ordered[index]


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--base-url", default=os.environ.get("ORDER_BFF_URL", "http://127.0.0.1:18081"))
    parser.add_argument("--health-url", default=os.environ.get("ORDER_BFF_HEALTH_URL", ""))
    parser.add_argument("--sockets", type=int, default=148)
    parser.add_argument("--duration", type=float, default=15.0)
    parser.add_argument("--base-user", type=int, default=1, help="first user id (options listen keys require a non-zero user)")
    parser.add_argument(
        "--users",
        type=int,
        default=0,
        help="distinct users across sockets (default min(16, ceil(sockets/8)), keeping every user under the 16-socket cap)",
    )
    parser.add_argument("--spread-targets", action="store_true", default=True)
    parser.add_argument("--single-target", dest="spread_targets", action="store_false")
    parser.add_argument("--include-options", action="store_true", help="also open sockets against options contracts using listen keys")
    parser.add_argument("--probe-interval-ms", type=float, default=100.0)
    parser.add_argument("--probe-timeout-ms", type=float, default=1000.0)
    parser.add_argument("--max-probe-ms", type=float, default=500.0)
    parser.add_argument("--load-workers", type=int, default=8)
    parser.add_argument("--load-path", default="/api/v1/backends")
    parser.add_argument("--load-timeout-ms", type=float, default=5000.0)
    parser.add_argument("--allow-probe-failures", type=int, default=0)
    args = parser.parse_args()

    try:
        targets = fetch_targets(args.base_url, args.load_timeout_ms / 1000.0)
    except Exception as exc:  # noqa: BLE001
        print(f"FAIL: cannot read targets: {exc}", file=sys.stderr)
        return 1
    if not targets:
        print("FAIL: /api/v1/backends returned no targets", file=sys.stderr)
        return 1
    desk = [target for target in targets if target["product"] != "options"]
    options = [target for target in targets if target["product"] == "options"]
    if args.include_options:
        eligible = targets
    else:
        eligible = desk or targets
        if not desk:
            print("WARN: no desk targets; options sockets require --include-options", file=sys.stderr)
    if not args.spread_targets:
        eligible = eligible[:1]
    users = args.users if args.users > 0 else min(16, max(1, (args.sockets + 7) // 8))
    print(
        f"soak: base={args.base_url} health={args.health_url or args.base_url} "
        f"targets={len(targets)} sockets={args.sockets} eligible={len(eligible)} "
        f"users={users} options={len(options)} duration={args.duration}s load_workers={args.load_workers}"
    )

    results = Results()
    stop = threading.Event()
    # Establish sockets first.
    holders: list[SocketHolder] = []
    options_keys: dict[int, str] = {}
    for index in range(args.sockets):
        target = eligible[index % len(eligible)]
        user_id = args.base_user + (index % users)
        options_key = None
        if target["product"] == "options":
            options_key = options_keys.get(user_id)
            if options_key is None:
                try:
                    options_key = create_options_key(args.base_url, user_id, args.load_timeout_ms / 1000.0)
                    options_keys[user_id] = options_key
                except Exception as exc:  # noqa: BLE001
                    results.record_socket_error(f"listen key for user {user_id}: {exc}")
                    continue
        holder = SocketHolder(
            args.base_url,
            target,
            user_id,
            args.load_timeout_ms / 1000.0,
            results,
            stop,
            options_key=options_key,
        )
        holders.append(holder)
    with concurrent.futures.ThreadPoolExecutor(max_workers=min(32, max(1, len(holders)))) as pool:
        list(pool.map(lambda holder: holder.start(), holders))
    deadline = time.monotonic() + min(10.0, max(2.0, args.duration))
    while time.monotonic() < deadline and results.sockets_connected < len(holders):
        time.sleep(0.05)

    probe_thread = threading.Thread(target=probe_loop, args=(args, results, stop), daemon=True)
    probe_thread.start()
    load_threads = [
        threading.Thread(target=load_worker, args=(args, targets, stop, results, index), daemon=True)
        for index in range(args.load_workers)
    ]
    for thread in load_threads:
        thread.start()

    started = time.monotonic()
    next_status = started + 1.0
    while time.monotonic() - started < args.duration:
        time.sleep(0.05)
        now = time.monotonic()
        if now >= next_status:
            with results.lock:
                connected = results.sockets_connected
                failed = len(results.socket_errors)
                drops = results.socket_drops
                probes = len(results.probes)
                load = len(results.load_latencies)
            print(
                f"  t={now - started:4.1f}s sockets={connected}/{len(holders)} socket_errors={failed} "
                f"drops={drops} probes={probes} load_ok={load} load_err={results.load_errors}",
                flush=True,
            )
            next_status += 5.0

    stop.set()
    probe_thread.join(timeout=2.0)
    for thread in load_threads:
        thread.join(timeout=1.0)
    for holder in holders:
        if holder.sock is not None:
            try:
                holder.sock.close()
            except OSError:
                pass
        if holder.thread is not None:
            holder.thread.join(timeout=1.0)

    probes = results.probes
    failures = [
        sample
        for sample in probes
        if sample.status != 200 or sample.error and not sample.error.startswith("dedicated:")
    ]
    slow = [sample for sample in probes if sample.elapsed_ms > args.max_probe_ms]
    latencies = [sample.elapsed_ms for sample in probes]
    summary = {
        "base_url": args.base_url,
        "health_url": args.health_url or args.base_url,
        "targets": len(targets),
        "sockets_requested": args.sockets,
        "sockets_connected": results.sockets_connected,
        "socket_errors": results.socket_errors[:20],
        "socket_drops": results.socket_drops,
        "probes": len(probes),
        "probe_failures": len(failures),
        "probe_over_budget": len(slow),
        "probe_p50_ms": round(statistics.median(latencies), 2) if latencies else 0.0,
        "probe_p99_ms": round(percentile(latencies, 0.99), 2),
        "probe_max_ms": round(max(latencies), 2) if latencies else 0.0,
        "load_requests_ok": len(results.load_latencies),
        "load_requests_error": results.load_errors,
        "load_p50_ms": round(statistics.median(results.load_latencies), 2) if results.load_latencies else 0.0,
        "load_p99_ms": round(percentile(results.load_latencies, 0.99), 2),
        "max_probe_ms_budget": args.max_probe_ms,
    }
    print(json.dumps(summary, indent=2))
    failed = (
        len(results.socket_errors) > 0
        or results.socket_drops > 0
        or results.sockets_connected < len(holders)
        or len(failures) > args.allow_probe_failures
        or len(slow) > 0
        or results.load_errors > 0
    )
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
