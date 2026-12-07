#!/usr/bin/env python3
"""Smoke one spot symbol and one perpetual symbol through the local BFF.

This script is transport-only: it talks to the order-system BFF over HTTP and
does not start or stop the stack. `scripts/demo-local-mvp.sh --smoke` starts the
single-node stack and invokes it with the matching addresses.

The flow exercises:
  * spot ledger placement, engine dispatch, fill ingestion and balances;
  * perp collateral bridge deposit, limit/market placement, funding and a
    reduce-only close, then a bridge withdrawal.
"""

from __future__ import annotations

import argparse
import json
import subprocess
import sys
import time
import urllib.error
import urllib.request
from decimal import Decimal
from typing import Any, Callable, Optional


class Client:
    def __init__(self, base: str, timeout: float) -> None:
        self.base = base.rstrip("/")
        self.timeout = timeout

    def request(
        self,
        method: str,
        path: str,
        body: Optional[dict[str, Any]] = None,
        *,
        action: bool = False,
    ) -> Any:
        data = None if body is None else json.dumps(body).encode()
        request = urllib.request.Request(self.base + path, data=data, method=method)
        request.add_header("Content-Type", "application/json")
        if action:
            request.add_header("X-Demo-Action", "submit")
        try:
            with urllib.request.urlopen(request, timeout=self.timeout) as response:
                payload = response.read()
                return json.loads(payload) if payload else None
        except urllib.error.HTTPError as error:
            detail = error.read().decode(errors="replace")
            raise RuntimeError(f"{method} {path} -> {error.code}: {detail}") from error
        except urllib.error.URLError as error:
            raise RuntimeError(f"{method} {path} -> {error.reason}") from error

    def get(self, path: str) -> Any:
        return self.request("GET", path)

    def post(self, path: str, body: dict[str, Any]) -> Any:
        return self.request("POST", path, body, action=True)


def wait_for(
    description: str,
    check: Callable[[], Optional[Any]],
    timeout: float,
    *,
    interval: float = 0.1,
) -> Any:
    deadline = time.monotonic() + timeout
    last: Any = None
    while time.monotonic() < deadline:
        try:
            last = check()
            if last is not None:
                return last
        except RuntimeError as error:  # keep polling through a transient refusal
            last = error
        time.sleep(interval)
    raise RuntimeError(f"{description} timed out; last={last!r}")


def balances(client: Client, target: str, user: int) -> dict[str, Decimal]:
    body = client.get(f"/demo/api/assets?target={target}&user_id={user}")
    rows = body.get("balances", []) if isinstance(body, dict) else []
    return {
        str(row["asset"]): Decimal(str(row["free"])) + Decimal(str(row["locked"]))
        for row in rows
    }


def wait_balance(
    client: Client,
    target: str,
    user: int,
    asset: str,
    expected: Decimal,
    timeout: float,
) -> None:
    def check() -> Optional[Decimal]:
        value = balances(client, target, user).get(asset)
        if value is not None and abs(value - expected) <= Decimal("0.00000001"):
            return value
        return None

    wait_for(f"{target} user {user} {asset}={expected}", check, timeout)


def submit_order(
    client: Client,
    target: str,
    body: dict[str, Any],
) -> tuple[Optional[str], Optional[str]]:
    payload = {"target": target, **body}
    result = client.post("/demo/api/orders", payload)
    if not isinstance(result, dict):
        raise RuntimeError(f"unexpected order response: {result!r}")
    intent = result.get("intent_id")
    state = result.get("state")
    if intent is None and state not in {"open", "filled"}:
        summary = result.get("error") or result.get("message") or result
        raise RuntimeError(f"order was not accepted: {summary}")
    return (str(intent) if intent is not None else None), state


def wait_order(
    client: Client,
    target: str,
    intent: Optional[str],
    state: Optional[str],
    wanted: set[str],
    timeout: float,
) -> dict[str, Any]:
    if intent is None:
        if state in wanted:
            return {"state": state}
        raise RuntimeError(f"order has no intent and state {state!r} not in {wanted}")

    def check() -> Optional[dict[str, Any]]:
        view = client.get(f"/demo/api/orders/{intent}?target={target}")
        current = view.get("state")
        if current in wanted or current == "rejected":
            return view
        return None

    view = wait_for(f"{target} order {intent} {wanted}", check, timeout)
    if view.get("state") == "rejected":
        raise RuntimeError(f"order {intent} rejected: {view}")
    return view


def wallet_transfer(
    client: Client,
    target: str,
    user: int,
    direction: str,
    amount: str,
    client_id: str,
    timeout: float,
) -> None:
    result = client.post(
        "/demo/api/wallet/transfer",
        {
            "user_id": user,
            "target": target,
            "direction": direction,
            "amount": amount,
            "client_transfer_id": client_id,
        },
    )
    transfer_id = result.get("transfer_id") if isinstance(result, dict) else None
    if transfer_id is None:
        raise RuntimeError(f"wallet transfer was not accepted: {result!r}")

    def check() -> Optional[dict[str, Any]]:
        rows = client.get(
            f"/demo/api/wallet/transfers?target={target}&user_id={user}&limit=32"
        )
        row = next(
            (entry for entry in rows if str(entry.get("transfer_id")) == str(transfer_id)),
            None,
        )
        if row is None:
            return None
        return row if row.get("state") in {"complete", "failed"} else None

    row = wait_for(f"wallet transfer {transfer_id}", check, timeout)
    if row.get("state") == "failed":
        raise RuntimeError(f"wallet transfer {transfer_id} failed: {row}")


def position_size(client: Client, target: str, user: int) -> Decimal:
    rows = client.get(f"/demo/api/perp/positions?target={target}&user_id={user}")
    for row in rows:
        size = Decimal(str(row["position"]["size"]))
        if size != 0:
            return size
    return Decimal(0)


def wait_position(
    client: Client,
    target: str,
    user: int,
    predicate: Callable[[Decimal], bool],
    description: str,
    timeout: float,
) -> Decimal:
    def check() -> Optional[Decimal]:
        size = position_size(client, target, user)
        return size if predicate(size) else None

    return wait_for(f"{target} user {user} position {description}", check, timeout)


def settle_funding(args: argparse.Namespace) -> None:
    if not args.perp_cli or not args.perp_ledger:
        print("funding: skipped (pass --perp-cli and --perp-ledger to exercise it)")
        return
    funding = json.loads(
        subprocess.check_output(
            [
                args.perp_cli,
                "--perp-addr",
                args.perp_ledger,
                "funding",
                "--instrument",
                str(args.perp_instrument),
            ],
            text=True,
        )
    )
    index = Decimal(str(funding["index"]))
    next_index = str(index + Decimal("6"))
    epoch = str(int(time.time()))
    subprocess.run(
        [
            args.perp_cli,
            "--perp-addr",
            args.perp_ledger,
            "funding-settle",
            "--instrument",
            str(args.perp_instrument),
            "--epoch",
            epoch,
            "--index",
            next_index,
        ],
        check=True,
        stdout=subprocess.DEVNULL,
    )
    print(f"funding: settled epoch {epoch} at index {next_index}")


def wait_assets_present(
    client: Client,
    target: str,
    user: int,
    assets: tuple[str, ...],
    timeout: float,
) -> dict[str, Decimal]:
    def check() -> Optional[dict[str, Decimal]]:
        values = balances(client, target, user)
        return values if all(asset in values for asset in assets) else None

    return wait_for(f"{target} user {user} assets {assets}", check, timeout)


def spot_flow(client: Client, args: argparse.Namespace) -> None:
    print(f"spot: checking ledger accounts on {args.spot_target}")
    wait_assets_present(
        client,
        args.spot_target,
        args.user_a,
        (args.base_asset, args.quote_asset),
        args.timeout,
    )
    wait_assets_present(
        client,
        args.spot_target,
        args.user_b,
        (args.base_asset, args.quote_asset),
        args.timeout,
    )
    before_a = balances(client, args.spot_target, args.user_a)
    before_b = balances(client, args.spot_target, args.user_b)
    volume = Decimal("0.1")
    price = Decimal(str(args.spot_price))

    buy_intent, buy_state = submit_order(
        client,
        args.spot_target,
        {
            "side": "Buy",
            "user_id": args.user_a,
            "type": "Limit",
            "tif": "GTC",
            "price": str(price),
            "volume": str(volume),
            "volume_unit": "base",
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": f"local-smoke-spot-buy-{args.run_id}",
        },
    )
    sell_intent, sell_state = submit_order(
        client,
        args.spot_target,
        {
            "side": "Sell",
            "user_id": args.user_b,
            "type": "Limit",
            "tif": "GTC",
            "price": str(price),
            "volume": str(volume),
            "volume_unit": "base",
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": f"local-smoke-spot-sell-{args.run_id}",
        },
    )
    wait_order(client, args.spot_target, buy_intent, buy_state, {"filled"}, args.timeout)
    wait_order(client, args.spot_target, sell_intent, sell_state, {"filled"}, args.timeout)

    wait_balance(
        client,
        args.spot_target,
        args.user_a,
        args.base_asset,
        before_a[args.base_asset] + volume,
        args.timeout,
    )
    wait_balance(
        client,
        args.spot_target,
        args.user_a,
        args.quote_asset,
        before_a[args.quote_asset] - volume * price,
        args.timeout,
    )
    wait_balance(
        client,
        args.spot_target,
        args.user_b,
        args.base_asset,
        before_b[args.base_asset] - volume,
        args.timeout,
    )
    wait_balance(
        client,
        args.spot_target,
        args.user_b,
        args.quote_asset,
        before_b[args.quote_asset] + volume * price,
        args.timeout,
    )
    print("spot: limit buy/sell filled and both ledger balances moved")


def perp_flow(client: Client, args: argparse.Namespace) -> None:
    print(f"perp: depositing collateral on {args.perp_target}")
    for user, suffix in ((args.user_a, "a"), (args.user_b, "b")):
        wallet_transfer(
            client,
            args.perp_target,
            user,
            "deposit",
            str(args.perp_deposit),
            f"local-smoke-deposit-{suffix}-{args.run_id}",
            args.timeout,
        )
    volume = Decimal("0.1")
    price = Decimal(str(args.perp_price))

    buy_intent, buy_state = submit_order(
        client,
        args.perp_target,
        {
            "side": "Buy",
            "user_id": args.user_a,
            "leverage": args.leverage,
            "type": "Limit",
            "tif": "GTC",
            "price": str(price),
            "volume": str(volume),
            "volume_unit": "base",
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": f"local-smoke-perp-buy-{args.run_id}",
        },
    )
    sell_intent, sell_state = submit_order(
        client,
        args.perp_target,
        {
            "side": "Sell",
            "user_id": args.user_b,
            "leverage": args.leverage,
            "type": "Limit",
            "tif": "GTC",
            "price": str(price),
            "volume": str(volume),
            "volume_unit": "base",
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": f"local-smoke-perp-sell-{args.run_id}",
        },
    )
    wait_order(client, args.perp_target, buy_intent, buy_state, {"open", "filled"}, args.timeout)
    wait_order(client, args.perp_target, sell_intent, sell_state, {"open", "filled"}, args.timeout)
    wait_position(client, args.perp_target, args.user_a, lambda size: size > 0, "long", args.timeout)
    wait_position(client, args.perp_target, args.user_b, lambda size: size < 0, "short", args.timeout)

    # A resting maker plus a market taker grows both positions by 0.05.
    resting_intent, resting_state = submit_order(
        client,
        args.perp_target,
        {
            "side": "Sell",
            "user_id": args.user_b,
            "leverage": args.leverage,
            "type": "Limit",
            "tif": "GTC",
            "price": str(price),
            "volume": "0.05",
            "volume_unit": "base",
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": f"local-smoke-perp-market-maker-{args.run_id}",
        },
    )
    wait_order(
        client,
        args.perp_target,
        resting_intent,
        resting_state,
        {"open", "filled"},
        args.timeout,
    )
    market_intent, market_state = submit_order(
        client,
        args.perp_target,
        {
            "side": "Buy",
            "user_id": args.user_a,
            "leverage": args.leverage,
            "type": "Market",
            "tif": "IOC",
            "volume": "0.05",
            "volume_unit": "base",
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": f"local-smoke-perp-market-buy-{args.run_id}",
        },
    )
    wait_order(
        client,
        args.perp_target,
        market_intent,
        market_state,
        {"open", "filled", "partially_filled"},
        args.timeout,
    )
    wait_position(
        client,
        args.perp_target,
        args.user_a,
        lambda size: abs(size) > Decimal("0.1"),
        "grown long",
        args.timeout,
    )
    wait_position(
        client,
        args.perp_target,
        args.user_b,
        lambda size: abs(size) > Decimal("0.1"),
        "grown short",
        args.timeout,
    )
    print("perp: limit and market fills opened both positions")

    settle_funding(args)

    # B rests a reduce-only buy; A sends a reduce-only market sell. The
    # reservation index and the fill-side flip guard must allow a clean flat.
    close_maker_intent, close_maker_state = submit_order(
        client,
        args.perp_target,
        {
            "side": "Buy",
            "user_id": args.user_b,
            "leverage": args.leverage,
            "type": "Limit",
            "tif": "GTC",
            "price": str(price),
            "volume": "0.15",
            "volume_unit": "base",
            "reduce_only": True,
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": f"local-smoke-perp-close-maker-{args.run_id}",
        },
    )
    wait_order(
        client,
        args.perp_target,
        close_maker_intent,
        close_maker_state,
        {"open", "filled"},
        args.timeout,
    )
    close_taker_intent, close_taker_state = submit_order(
        client,
        args.perp_target,
        {
            "side": "Sell",
            "user_id": args.user_a,
            "leverage": args.leverage,
            "type": "Market",
            "tif": "IOC",
            "volume": "0.15",
            "volume_unit": "base",
            "reduce_only": True,
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": f"local-smoke-perp-close-market-{args.run_id}",
        },
    )
    wait_order(
        client,
        args.perp_target,
        close_taker_intent,
        close_taker_state,
        {"open", "filled", "partially_filled"},
        args.timeout,
    )
    wait_position(
        client,
        args.perp_target,
        args.user_a,
        lambda size: abs(size) < Decimal("1e-9"),
        "flat after reduce-only close",
        args.timeout,
    )
    wait_position(
        client,
        args.perp_target,
        args.user_b,
        lambda size: abs(size) < Decimal("1e-9"),
        "flat after reduce-only close",
        args.timeout,
    )
    print("perp: reduce-only close flattened both positions")

    wallet_transfer(
        client,
        args.perp_target,
        args.user_a,
        "withdraw",
        str(args.perp_withdraw),
        f"local-smoke-withdraw-a-{args.run_id}",
        args.timeout,
    )
    print("perp: collateral withdrawal completed")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--bff", default="http://127.0.0.1:24900")
    parser.add_argument("--spot-target", default="btcusdt")
    parser.add_argument("--perp-target", default="btcusdt-perp")
    parser.add_argument("--user-a", type=int, default=1)
    parser.add_argument("--user-b", type=int, default=2)
    parser.add_argument("--base-asset", default="BTC")
    parser.add_argument("--quote-asset", default="USDT")
    parser.add_argument("--spot-price", default="60000")
    parser.add_argument("--perp-price", default="60000")
    parser.add_argument("--perp-deposit", default="1000")
    parser.add_argument("--perp-withdraw", default="100")
    parser.add_argument("--leverage", type=int, default=10)
    parser.add_argument("--perp-instrument", type=int, default=1)
    parser.add_argument("--perp-cli", default="")
    parser.add_argument("--perp-ledger", default="")
    parser.add_argument("--timeout", type=float, default=20)
    args = parser.parse_args()
    args.run_id = str(int(time.time() * 1000))

    client = Client(args.bff, timeout=5)
    print(
        f"smoke: BFF={args.bff} spot={args.spot_target} perp={args.perp_target} "
        f"users={args.user_a}/{args.user_b}"
    )
    spot_flow(client, args)
    perp_flow(client, args)
    print("smoke OK: spot fill + perp bridge/limit/market/funding/reduce-only/withdraw")
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as error:
        print(f"smoke FAILED: {error}", file=sys.stderr)
        sys.exit(1)
