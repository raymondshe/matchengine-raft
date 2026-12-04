#!/usr/bin/env python3
"""Closed-loop benchmark for the demo order-system BFF.

The script talks to `/demo/api/orders` (and the amend/cancel routes) over
HTTP/1.1 keep-alive, measures client-side latency per request and keeps the
engine sequences of resting orders so a run can be cleaned up.

It is intentionally dependency-light: `httpx` is the only third-party import.
The BFF under test is normally reached through

    kubectl -n match-eu-1 port-forward svc/orders 24300:24300

A ledger-enforced target (one with `ledgerAddr`/`ledgerTarget`) answers with an
empty `events` list: the BFF reports the ledger view and does not replay engine
events. The engine sequence in that body is authoritative, so amend follows
`body["sequence"]` when no `amended` event is present.

Example:

    python3 scripts/bench_order_system.py suite \
        --base-url http://127.0.0.1:24300 --target eurusd --user 9001 \
        --count 200 --concurrency 16 --last-trade 1.0 \
        --orders-out /tmp/eurusd-bench-orders.json
"""

from __future__ import annotations

import argparse
import asyncio
import json
import statistics
import sys
import time
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
from typing import Any

import httpx

DEFAULT_BASE_URL = "http://127.0.0.1:24300"
DEFAULT_TARGET = "eurusd"
DEFAULT_USER = 9001
DEFAULT_LAST_TRADE = "1.0"


@dataclass
class Spec:
    label: str
    payload: dict[str, Any]
    resting: bool
    ledger_price: str | None = None
    expected_kind: str | None = None


def specs(last_trade: str, expiry_ms: int) -> dict[str, Spec]:
    """Every ticket shape the order desk exposes, with non-crossing terms.

    All prices are deliberately away from the 1.0 last trade and from each
    other, so limit/post/iceberg/GTD/Day/stops rest and the immediate types do
    not consume the book. Market+stop orders are parked or cancelled.
    """

    def order(side: str, kind: str, **extra: Any) -> dict[str, Any]:
        payload: dict[str, Any] = {
            "side": side,
            "type": kind,
            "volume": "1",
        }
        payload.update(extra)
        return payload

    return {
        # Immediate / non-resting shapes run first against an empty book.
        "market_buy": Spec(
            "market_buy",
            order("Buy", "Market"),
            resting=False,
            expected_kind="cancelled",
        ),
        "market_sell": Spec(
            "market_sell",
            order("Sell", "Market"),
            resting=False,
            expected_kind="cancelled",
        ),
        "ioc_buy": Spec(
            "ioc_buy",
            order("Buy", "Limit", price="1.2", tif="IOC"),
            resting=False,
            expected_kind="cancelled",
        ),
        "ioc_sell": Spec(
            "ioc_sell",
            order("Sell", "Limit", price="0.8", tif="IOC"),
            resting=False,
            expected_kind="cancelled",
        ),
        "fok_buy": Spec(
            "fok_buy",
            order("Buy", "Limit", price="1.2", tif="FOK"),
            resting=False,
            expected_kind="rejected",
        ),
        "fok_sell": Spec(
            "fok_sell",
            order("Sell", "Limit", price="0.8", tif="FOK"),
            resting=False,
            expected_kind="rejected",
        ),
        # Resting shapes.
        "limit_buy": Spec(
            "limit_buy",
            order("Buy", "Limit", price="0.5", tif="GTC"),
            resting=True,
            ledger_price="0.5",
            expected_kind="rested",
        ),
        "limit_sell": Spec(
            "limit_sell",
            order("Sell", "Limit", price="1.5", tif="GTC"),
            resting=True,
            ledger_price="1.5",
            expected_kind="rested",
        ),
        "post_only_buy": Spec(
            "post_only_buy",
            order("Buy", "Limit", price="0.5", tif="GTC", post_only=True),
            resting=True,
            ledger_price="0.5",
            expected_kind="rested",
        ),
        "iceberg_sell": Spec(
            "iceberg_sell",
            order(
                "Sell",
                "Limit",
                price="1.5",
                tif="GTC",
                volume="10",
                display_volume="1",
            ),
            resting=True,
            ledger_price="1.5",
            expected_kind="rested",
        ),
        "gtd_buy": Spec(
            "gtd_buy",
            order("Buy", "Limit", price="0.5", tif="GTD", expiry_ms=expiry_ms),
            resting=True,
            ledger_price="0.5",
            expected_kind="rested",
        ),
        "day_buy": Spec(
            "day_buy",
            order("Buy", "Limit", price="0.5", tif="Day"),
            resting=True,
            ledger_price="0.5",
            expected_kind="rested",
        ),
        "stop_market_buy": Spec(
            "stop_market_buy",
            order("Buy", "Market", stop_price="1.2"),
            resting=True,
            # `market_reference_price` uses the last trade for a stop-market.
            ledger_price=last_trade,
            expected_kind="rested",
        ),
        "stop_limit_buy": Spec(
            "stop_limit_buy",
            order(
                "Buy",
                "Limit",
                price="1.25",
                tif="GTC",
                stop_price="1.2",
            ),
            resting=True,
            ledger_price="1.25",
            expected_kind="rested",
        ),
    }


def percentile(values: list[float], pct: float) -> float:
    if not values:
        return 0.0
    ordered = sorted(values)
    index = min(len(ordered) - 1, max(0, round((pct / 100.0) * (len(ordered) - 1))))
    return ordered[index]


def summarize(
    label: str,
    latencies: list[float],
    wall: float,
    statuses: Counter[int],
    kinds: Counter[str],
    errors: Counter[str],
) -> dict[str, Any]:
    return {
        "label": label,
        "count": len(latencies),
        "rps": len(latencies) / wall if wall > 0 else 0.0,
        "wall_s": wall,
        "min_ms": min(latencies) * 1000 if latencies else 0.0,
        "mean_ms": statistics.mean(latencies) * 1000 if latencies else 0.0,
        "p50_ms": percentile(latencies, 50) * 1000,
        "p95_ms": percentile(latencies, 95) * 1000,
        "p99_ms": percentile(latencies, 99) * 1000,
        "max_ms": max(latencies) * 1000 if latencies else 0.0,
        "statuses": dict(sorted(statuses.items())),
        "event_kinds": dict(sorted(kinds.items())),
        "errors": dict(errors.most_common(5)),
    }


def print_row(row: dict[str, Any]) -> None:
    print(
        f"{row['label']:18s} n={row['count']:5d} "
        f"rps={row['rps']:8.1f} "
        f"p50={row['p50_ms']:7.2f}ms p95={row['p95_ms']:7.2f}ms "
        f"p99={row['p99_ms']:7.2f}ms max={row['max_ms']:7.2f}ms "
        f"status={row['statuses']} kinds={row['event_kinds']} "
        f"errors={row['errors']}",
        flush=True,
    )


def order_record(
    label: str, sequence: int, side: str, ledger_price: str
) -> dict[str, Any]:
    return {
        "label": label,
        "sequence": sequence,
        "side": side,
        "price": ledger_price,
    }


def save_orders(path: Path, orders: list[dict[str, Any]]) -> None:
    path.write_text(json.dumps(orders, indent=2) + "\n")


def load_orders(path: Path) -> list[dict[str, Any]]:
    return json.loads(path.read_text())


async def post(
    client: httpx.AsyncClient,
    sem: asyncio.Semaphore,
    url: str,
    payload: dict[str, Any],
) -> tuple[float, int, dict[str, Any] | None, str | None]:
    async with sem:
        started = time.perf_counter()
        try:
            response = await client.post(
                url,
                json=payload,
                headers={"X-Demo-Action": "submit"},
            )
            elapsed = time.perf_counter() - started
            try:
                body = response.json()
            except ValueError:
                body = None
            return elapsed, response.status_code, body, None
        except Exception as error:  # noqa: BLE001 - benchmark records any client failure
            elapsed = time.perf_counter() - started
            return elapsed, 0, None, f"{type(error).__name__}: {error}"


def body_error(body: dict[str, Any] | None) -> str | None:
    if not body:
        return None
    error = body.get("error")
    if isinstance(error, dict):
        return str(error.get("kind") or error.get("message") or error)
    if isinstance(error, str):
        return error
    return None


async def place_spec(
    *,
    client: httpx.AsyncClient,
    base_url: str,
    target: str,
    user: int,
    spec: Spec,
    count: int,
    concurrency: int,
    warmup: int,
    orders: list[dict[str, Any]],
) -> dict[str, Any]:
    url = f"{base_url}/demo/api/orders"
    payload = dict(spec.payload)
    payload["user_id"] = user
    payload["target"] = target

    # Warm-up uses the same path but its latency is discarded. Resting warm-up
    # orders are still tracked so cleanup removes them.
    if warmup:
        warm_sem = asyncio.Semaphore(concurrency)
        warm_tasks = [
            post(client, warm_sem, url, payload) for _ in range(warmup)
        ]
        warm_results = await asyncio.gather(*warm_tasks)
        for _, status, body, _ in warm_results:
            if spec.resting and status == 200 and body:
                sequence = body.get("sequence")
                if isinstance(sequence, int):
                    side = payload["side"]
                    orders.append(
                        order_record(
                            spec.label,
                            sequence,
                            side,
                            spec.ledger_price or "0",
                        )
                    )

    sem = asyncio.Semaphore(concurrency)
    started = time.perf_counter()
    results = await asyncio.gather(
        *(post(client, sem, url, payload) for _ in range(count))
    )
    wall = time.perf_counter() - started

    latencies: list[float] = []
    statuses: Counter[int] = Counter()
    kinds: Counter[str] = Counter()
    errors: Counter[str] = Counter()
    saw_events = False
    for latency, status, body, error in results:
        latencies.append(latency)
        statuses[status] += 1
        if error:
            errors[error] += 1
        if body:
            events = body.get("events") or []
            if events:
                saw_events = True
            for event in events:
                kind = event.get("kind")
                if isinstance(kind, str):
                    kinds[kind] += 1
            err = body_error(body)
            if err:
                errors[err] += 1
        if spec.resting and status == 200 and body:
            sequence = body.get("sequence")
            if isinstance(sequence, int):
                orders.append(
                    order_record(
                        spec.label,
                        sequence,
                        payload["side"],
                        spec.ledger_price or "0",
                    )
                )

    row = summarize(spec.label, latencies, wall, statuses, kinds, errors)
    # A ledger-enforced target reports no events at all, so an empty kind set
    # there is expected and not a missing-event failure.
    if spec.expected_kind and saw_events:
        expected = spec.expected_kind
        if kinds.get(expected, 0) == 0:
            print(
                f"warning: {spec.label} produced no {expected} event "
                f"(kinds={dict(kinds)})",
                file=sys.stderr,
            )
    print_row(row)
    return row


async def amend_orders(
    *,
    client: httpx.AsyncClient,
    base_url: str,
    target: str,
    user: int,
    orders: list[dict[str, Any]],
    count: int,
    concurrency: int,
    new_volume: str,
) -> dict[str, Any]:
    url = f"{base_url}/demo/api/orders/amend"
    selected = [order for order in orders if order["label"] == "limit_buy"]
    if not selected:
        # Fall back to any resting buy.
        selected = [order for order in orders if order["side"] == "Buy"]
    if count > 0:
        selected = selected[:count]
    if not selected:
        raise SystemExit("no resting buy orders available to amend")

    async def run_one(order: dict[str, Any]) -> tuple[Any, ...]:
        payload = {
            "user_id": user,
            "target": target,
            "side": order["side"],
            "price": order["price"],
            "sequence": order["sequence"],
            "new_volume": new_volume,
        }
        latency, status, body, error = await post(
            client, sem, url, payload
        )
        new_sequence = None
        if body:
            for event in body.get("events") or []:
                if event.get("kind") == "amended":
                    new_sequence = event.get("order_sequence")
                    break
            # Ledger-enforced targets answer with no events; the ledger view
            # carries the authoritative (possibly re-inserted) sequence.
            if new_sequence is None:
                sequence = body.get("sequence")
                if isinstance(sequence, int):
                    new_sequence = sequence
        return latency, status, body, error, order, new_sequence

    sem = asyncio.Semaphore(concurrency)
    started = time.perf_counter()
    results = await asyncio.gather(*(run_one(order) for order in selected))
    wall = time.perf_counter() - started

    latencies: list[float] = []
    statuses: Counter[int] = Counter()
    kinds: Counter[str] = Counter()
    errors: Counter[str] = Counter()
    for latency, status, body, error, order, new_sequence in results:
        latencies.append(latency)
        statuses[status] += 1
        if error:
            errors[error] += 1
        if body:
            for event in body.get("events") or []:
                kind = event.get("kind")
                if isinstance(kind, str):
                    kinds[kind] += 1
            err = body_error(body)
            if err:
                errors[err] += 1
        if isinstance(new_sequence, int):
            order["sequence"] = new_sequence
        elif status != 200:
            errors[f"amend_status_{status}"] += 1

    row = summarize("amend", latencies, wall, statuses, kinds, errors)
    print_row(row)
    return row


async def cancel_orders(
    *,
    client: httpx.AsyncClient,
    base_url: str,
    target: str,
    user: int,
    orders: list[dict[str, Any]],
    concurrency: int,
    keep_failures: bool,
) -> tuple[dict[str, Any], list[dict[str, Any]]]:
    url = f"{base_url}/demo/api/orders/cancel"
    sem = asyncio.Semaphore(concurrency)

    async def run_one(
        order: dict[str, Any],
    ) -> tuple[Any, ...]:
        payload = {
            "user_id": user,
            "target": target,
            "side": order["side"],
            "price": order["price"],
            "sequence": order["sequence"],
        }
        latency, status, body, error = await post(
            client, sem, url, payload
        )
        return latency, status, body, error, order

    started = time.perf_counter()
    results = await asyncio.gather(*(run_one(order) for order in orders))
    wall = time.perf_counter() - started

    latencies: list[float] = []
    statuses: Counter[int] = Counter()
    kinds: Counter[str] = Counter()
    errors: Counter[str] = Counter()
    failed: list[dict[str, Any]] = []
    for latency, status, body, error, order in results:
        latencies.append(latency)
        statuses[status] += 1
        if error:
            errors[error] += 1
        if body:
            for event in body.get("events") or []:
                kind = event.get("kind")
                if isinstance(kind, str):
                    kinds[kind] += 1
            err = body_error(body)
            if err:
                errors[err] += 1
        if status != 200 and keep_failures:
            failed.append(order)

    row = summarize("cancel", latencies, wall, statuses, kinds, errors)
    print_row(row)
    return row, failed


async def run_suite(args: argparse.Namespace) -> None:
    base_url = args.base_url.rstrip("/")
    expiry_ms = int(time.time() * 1000) + args.gtd_horizon_s * 1000
    all_specs = specs(args.last_trade, expiry_ms)
    selected = args.types or list(all_specs)
    orders: list[dict[str, Any]] = []
    rows: list[dict[str, Any]] = []

    limits = httpx.Limits(
        max_connections=max(args.concurrency, 1),
        max_keepalive_connections=max(args.concurrency, 1),
    )
    timeout = httpx.Timeout(args.timeout_s, connect=5.0)
    async with httpx.AsyncClient(limits=limits, timeout=timeout) as client:
        for label in selected:
            if label not in all_specs:
                raise SystemExit(f"unknown order type: {label}")
            row = await place_spec(
                client=client,
                base_url=base_url,
                target=args.target,
                user=args.user,
                spec=all_specs[label],
                count=args.count,
                concurrency=args.concurrency,
                warmup=args.warmup,
                orders=orders,
            )
            rows.append(row)
            if args.orders_out:
                save_orders(Path(args.orders_out), orders)

        if args.amend:
            amend_row = await amend_orders(
                client=client,
                base_url=base_url,
                target=args.target,
                user=args.user,
                orders=orders,
                count=args.amend_count,
                concurrency=args.concurrency,
                new_volume=args.amend_volume,
            )
            rows.append(amend_row)
            if args.orders_out:
                save_orders(Path(args.orders_out), orders)

        if args.cleanup and orders:
            # Multiple ledger binds can lag; a failed cancel is retried once.
            _, failed = await cancel_orders(
                client=client,
                base_url=base_url,
                target=args.target,
                user=args.user,
                orders=orders,
                concurrency=args.concurrency,
                keep_failures=True,
            )
            if failed:
                await asyncio.sleep(1.0)
                _, failed = await cancel_orders(
                    client=client,
                    base_url=base_url,
                    target=args.target,
                    user=args.user,
                    orders=failed,
                    concurrency=args.concurrency,
                    keep_failures=True,
                )
            orders = failed
            if args.orders_out:
                save_orders(Path(args.orders_out), orders)

    if args.out:
        Path(args.out).write_text(
            json.dumps({"suite": rows, "orders": orders}, indent=2) + "\n"
        )
    print(f"remaining tracked orders: {len(orders)}")
    if orders:
        print("run `cleanup --orders-file` to cancel the rest")


async def run_throughput(args: argparse.Namespace) -> None:
    base_url = args.base_url.rstrip("/")
    expiry_ms = int(time.time() * 1000) + 3600_000
    all_specs = specs(args.last_trade, expiry_ms)
    spec = all_specs[args.type]
    rows: list[dict[str, Any]] = []
    limits = httpx.Limits(
        max_connections=max(max(args.concurrency), 1),
        max_keepalive_connections=max(max(args.concurrency), 1),
    )
    timeout = httpx.Timeout(args.timeout_s, connect=5.0)
    async with httpx.AsyncClient(limits=limits, timeout=timeout) as client:
        for concurrency in args.concurrency:
            row = await place_spec(
                client=client,
                base_url=base_url,
                target=args.target,
                user=args.user,
                spec=spec,
                count=args.count,
                concurrency=concurrency,
                warmup=args.warmup,
                orders=[],
            )
            row["concurrency"] = concurrency
            rows.append(row)
    if args.out:
        Path(args.out).write_text(json.dumps(rows, indent=2) + "\n")


async def run_batch(args: argparse.Namespace) -> None:
    """Concurrent `/demo/api/orders/batch` calls (one engine entry per batch)."""
    base_url = args.base_url.rstrip("/")
    url = f"{base_url}/demo/api/orders/batch"
    orders: list[dict[str, Any]] = []

    def tickets() -> list[dict[str, Any]]:
        return [
            {
                "side": "Buy",
                "user_id": args.user,
                "target": args.target,
                "type": "Limit",
                "price": args.price,
                "volume": "1",
                "tif": "GTC",
            }
            for _ in range(args.batch_size)
        ]

    sem = asyncio.Semaphore(args.concurrency)

    async def one() -> tuple[float, int, dict[str, Any] | None, str | None]:
        return await post(client, sem, url, {"orders": tickets()})

    limits = httpx.Limits(
        max_connections=max(args.concurrency, 1),
        max_keepalive_connections=max(args.concurrency, 1),
    )
    timeout = httpx.Timeout(args.timeout_s, connect=5.0)
    async with httpx.AsyncClient(limits=limits, timeout=timeout) as client:
        if args.warmup:
            warm = await asyncio.gather(
                *(post(client, sem, url, {"orders": tickets()}) for _ in range(args.warmup))
            )
            for _, status, body, _ in warm:
                for item in (body or {}).get("results") or []:
                    sequence = item.get("sequence")
                    if status == 200 and isinstance(sequence, int):
                        orders.append(
                            order_record("batch_limit_buy", sequence, "Buy", args.price)
                        )

        started = time.perf_counter()
        results = await asyncio.gather(*(one() for _ in range(args.batches)))
        wall = time.perf_counter() - started

    latencies: list[float] = []
    statuses: Counter[int] = Counter()
    kinds: Counter[str] = Counter()
    errors: Counter[str] = Counter()
    bind_errors = 0
    for latency, status, body, error in results:
        latencies.append(latency)
        statuses[status] += 1
        if error:
            errors[error] += 1
        if body:
            if body.get("bind_error"):
                bind_errors += 1
                errors[str(body["bind_error"])] += 1
            for item in body.get("results") or []:
                sequence = item.get("sequence")
                if status == 200 and isinstance(sequence, int):
                    orders.append(
                        order_record("batch_limit_buy", sequence, "Buy", args.price)
                    )
                for event in item.get("events") or []:
                    kind = event.get("kind")
                    if isinstance(kind, str):
                        kinds[kind] += 1
                item_error = body_error(item)
                if item_error:
                    errors[item_error] += 1

    total_orders = args.batches * args.batch_size
    row = summarize(
        f"batch_{args.batch_size}",
        latencies,
        wall,
        statuses,
        kinds,
        errors,
    )
    row["batches"] = args.batches
    row["batch_size"] = args.batch_size
    row["orders"] = total_orders
    row["orders_per_s"] = total_orders / wall if wall > 0 else 0.0
    row["per_order_ms"] = (
        percentile(latencies, 50) * 1000 / args.batch_size if latencies else 0.0
    )
    row["bind_errors"] = bind_errors
    print_row(row)
    print(
        f"  batches={args.batches} batch_size={args.batch_size} "
        f"orders={total_orders} orders_per_s={row['orders_per_s']:.1f} "
        f"per_order_ms={row['per_order_ms']:.3f} bind_errors={bind_errors}",
        flush=True,
    )

    if args.cleanup and orders:
        # Cleanup is deliberately outside the measured window.
        async with httpx.AsyncClient(limits=limits, timeout=timeout) as client:
            _, failed = await cancel_orders(
                client=client,
                base_url=base_url,
                target=args.target,
                user=args.user,
                orders=orders,
                concurrency=args.concurrency,
                keep_failures=True,
            )
            orders = failed
    if args.orders_out:
        save_orders(Path(args.orders_out), orders)
    if args.out:
        Path(args.out).write_text(json.dumps(row, indent=2) + "\n")


async def run_amend(args: argparse.Namespace) -> None:
    base_url = args.base_url.rstrip("/")
    orders = load_orders(Path(args.orders_file))
    limits = httpx.Limits(
        max_connections=max(args.concurrency, 1),
        max_keepalive_connections=max(args.concurrency, 1),
    )
    timeout = httpx.Timeout(args.timeout_s, connect=5.0)
    async with httpx.AsyncClient(limits=limits, timeout=timeout) as client:
        row = await amend_orders(
            client=client,
            base_url=base_url,
            target=args.target,
            user=args.user,
            orders=orders,
            count=args.count,
            concurrency=args.concurrency,
            new_volume=args.new_volume,
        )
        save_orders(Path(args.orders_file), orders)
        if args.cleanup:
            _, failed = await cancel_orders(
                client=client,
                base_url=base_url,
                target=args.target,
                user=args.user,
                orders=orders,
                concurrency=args.concurrency,
                keep_failures=True,
            )
            save_orders(Path(args.orders_file), failed)
    if args.out:
        Path(args.out).write_text(json.dumps(row, indent=2) + "\n")


async def run_cleanup(args: argparse.Namespace) -> None:
    base_url = args.base_url.rstrip("/")
    orders = load_orders(Path(args.orders_file))
    limits = httpx.Limits(
        max_connections=max(args.concurrency, 1),
        max_keepalive_connections=max(args.concurrency, 1),
    )
    timeout = httpx.Timeout(args.timeout_s, connect=5.0)
    async with httpx.AsyncClient(limits=limits, timeout=timeout) as client:
        _, failed = await cancel_orders(
            client=client,
            base_url=base_url,
            target=args.target,
            user=args.user,
            orders=orders,
            concurrency=args.concurrency,
            keep_failures=True,
        )
        if failed and args.retry:
            await asyncio.sleep(1.0)
            _, failed = await cancel_orders(
                client=client,
                base_url=base_url,
                target=args.target,
                user=args.user,
                orders=failed,
                concurrency=args.concurrency,
                keep_failures=True,
            )
        save_orders(Path(args.orders_file), failed)
        print(f"remaining tracked orders: {len(failed)}")


async def run_seed(args: argparse.Namespace) -> None:
    base_url = args.base_url.rstrip("/")
    async with httpx.AsyncClient(
        timeout=httpx.Timeout(args.timeout_s, connect=5.0)
    ) as client:
        for side in ("Sell", "Buy"):
            payload = {
                "side": side,
                "user_id": args.user,
                "target": args.target,
                "type": "Limit",
                "price": args.last_trade,
                "volume": "1",
                "tif": "GTC",
            }
            latency, status, body, error = await post(
                client, asyncio.Semaphore(1), f"{base_url}/demo/api/orders", payload
            )
            print(
                json.dumps(
                    {
                        "side": side,
                        "status": status,
                        "latency_ms": round(latency * 1000, 3),
                        "sequence": (body or {}).get("sequence"),
                        "events": [
                            {
                                "kind": event.get("kind"),
                                "order_sequence": event.get("order_sequence"),
                                "counterparty_sequence": event.get("counterparty_sequence"),
                            }
                            for event in (body or {}).get("events") or []
                        ],
                        "error": error or body_error(body),
                    }
                )
            )
        await asyncio.sleep(args.settle_s)


def add_common(parser: argparse.ArgumentParser) -> None:
    parser.add_argument("--base-url", default=DEFAULT_BASE_URL)
    parser.add_argument("--target", default=DEFAULT_TARGET)
    parser.add_argument("--user", type=int, default=DEFAULT_USER)
    parser.add_argument("--timeout-s", type=float, default=30.0)
    parser.add_argument("--orders-file", default="/tmp/order-system-bench-orders.json")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    sub = parser.add_subparsers(dest="command", required=True)

    suite = sub.add_parser("suite", help="run every ticket shape, amend and cancel")
    add_common(suite)
    suite.add_argument("--count", type=int, default=200)
    suite.add_argument("--warmup", type=int, default=20)
    suite.add_argument("--concurrency", type=int, default=16)
    suite.add_argument("--last-trade", default=DEFAULT_LAST_TRADE)
    suite.add_argument("--gtd-horizon-s", type=int, default=3600)
    suite.add_argument("--types", nargs="*", default=None)
    suite.add_argument("--amend", action=argparse.BooleanOptionalAction, default=True)
    suite.add_argument("--amend-count", type=int, default=200)
    suite.add_argument("--amend-volume", default="2")
    suite.add_argument("--cleanup", action=argparse.BooleanOptionalAction, default=True)
    suite.add_argument("--orders-out", default=None)
    suite.add_argument("--out", default=None)

    throughput = sub.add_parser("throughput", help="concurrency sweep for one shape")
    add_common(throughput)
    throughput.add_argument("--type", default="ioc_buy")
    throughput.add_argument("--count", type=int, default=500)
    throughput.add_argument("--warmup", type=int, default=50)
    throughput.add_argument(
        "--concurrency", nargs="+", type=int, default=[1, 8, 32, 64, 128]
    )
    throughput.add_argument("--last-trade", default=DEFAULT_LAST_TRADE)
    throughput.add_argument("--out", default=None)

    batch = sub.add_parser(
        "batch", help="concurrent batch-entry requests (one engine entry per batch)"
    )
    add_common(batch)
    batch.add_argument("--batches", type=int, default=10)
    batch.add_argument("--batch-size", type=int, default=64)
    batch.add_argument("--concurrency", type=int, default=4)
    batch.add_argument("--warmup", type=int, default=2)
    batch.add_argument("--price", default="0.5")
    batch.add_argument("--cleanup", action=argparse.BooleanOptionalAction, default=True)
    batch.add_argument("--orders-out", default=None)
    batch.add_argument("--out", default=None)

    amend = sub.add_parser("amend", help="amend resting orders from an orders file")
    add_common(amend)
    amend.add_argument("--count", type=int, default=0)  # 0 = all
    amend.add_argument("--concurrency", type=int, default=16)
    amend.add_argument("--new-volume", default="2")
    amend.add_argument("--cleanup", action="store_true")
    amend.add_argument("--out", default=None)

    cancel = sub.add_parser("cleanup", help="cancel every tracked order")
    add_common(cancel)
    cancel.add_argument("--concurrency", type=int, default=16)
    cancel.add_argument("--retry", action=argparse.BooleanOptionalAction, default=True)

    seed = sub.add_parser("seed", help="establish a last trade on an empty book")
    add_common(seed)
    seed.add_argument("--last-trade", default=DEFAULT_LAST_TRADE)
    seed.add_argument("--settle-s", type=float, default=1.0)

    args = parser.parse_args()
    if args.command == "suite":
        asyncio.run(run_suite(args))
    elif args.command == "throughput":
        asyncio.run(run_throughput(args))
    elif args.command == "batch":
        asyncio.run(run_batch(args))
    elif args.command == "amend":
        asyncio.run(run_amend(args))
    elif args.command == "cleanup":
        asyncio.run(run_cleanup(args))
    elif args.command == "seed":
        asyncio.run(run_seed(args))


if __name__ == "__main__":
    main()
