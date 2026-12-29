#!/usr/bin/env python3
"""Keep a two-sided spot ladder alive and send small market orders through it.

The simulator is a lab client of the order-system BFF. It quotes `--levels`
post-only limit orders on each side of a reference price with the maker user and
sends alternating market buys/sells from the taker user, so the terminal shows a
live spot book and trade tape. It never touches the perpetual book.

Local example:

    python3 scripts/spot-sim.py \
      --bff http://127.0.0.1:24900 \
      --target btcusdt --price 60000 \
      --maker-user 1 --taker-user 2 \
      --levels 6 --spread 10 --step 10 --size 0.001 \
      --trade-every 3

Run it with `--dry-run --once` first to inspect the planned ladder.
"""

import argparse
import json
import logging
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from dataclasses import dataclass
from decimal import Decimal
from decimal import ROUND_HALF_UP
from typing import Dict
from typing import List
from typing import Optional

LOG = logging.getLogger("spot-sim")
PRICE_TICK = Decimal("0.01")
QTY_TICK = Decimal("0.0001")
TERMINAL_STATES = {"filled", "cancelled", "rejected", "expired", "unknown"}


def fmt(value: Decimal) -> str:
    return format(value, "f")


def q_price(value: Decimal) -> Decimal:
    return value.quantize(PRICE_TICK, rounding=ROUND_HALF_UP)


def q_qty(value: Decimal) -> Decimal:
    return value.quantize(QTY_TICK, rounding=ROUND_HALF_UP)


class BffError(RuntimeError):
    pass


class Bff:
    def __init__(self, base: str, target: str, timeout: float) -> None:
        self.base = base.rstrip("/")
        self.target = target
        self.timeout = timeout
        self._client_seq = 0

    def _request(
        self,
        method: str,
        path: str,
        body: Optional[dict] = None,
        action: bool = False,
    ):
        url = path if path.startswith("http") else self.base + path
        headers = {"Content-Type": "application/json"}
        if action:
            headers["X-Demo-Action"] = "submit"
        data = json.dumps(body).encode() if body is not None else None
        request = urllib.request.Request(url, data=data, method=method, headers=headers)
        try:
            with urllib.request.urlopen(request, timeout=self.timeout) as response:
                raw = response.read()
                return response.status, json.loads(raw) if raw else {}
        except urllib.error.HTTPError as error:
            raw = error.read()
            try:
                detail = json.loads(raw)
            except ValueError:
                detail = raw.decode(errors="replace")
            raise BffError(f"{method} {url} -> {error.code}: {detail}") from error
        except urllib.error.URLError as error:
            raise BffError(f"{method} {url} -> {error}") from error

    def get(self, path: str):
        return self._request("GET", path)[1]

    def post(self, path: str, body: dict):
        return self._request("POST", path, body, action=True)[1]

    def assets(self, user: int) -> Dict[str, Decimal]:
        query = urllib.parse.urlencode({"target": self.target, "user_id": user})
        data = self.get(f"/api/v1/assets?{query}")
        balances: Dict[str, Decimal] = {}
        for balance in data.get("balances") or []:
            asset = balance.get("asset")
            if asset:
                balances[asset] = Decimal(str(balance.get("free", "0")))
        return balances

    def open_orders(self, user: int) -> List[dict]:
        query = urllib.parse.urlencode(
            {"symbol": self.target, "userId": user}
        )
        data = self.get(f"/api/v3/openOrders?{query}")
        orders: List[dict] = []
        for row in data or []:
            desk = row.get("desk") or {}
            if desk.get("parked"):
                continue
            order = desk.get("order") or {}
            sequence = order.get("sequence", row.get("orderId"))
            if sequence is None:
                continue
            side = str(order.get("side") or row.get("side") or "")
            side = {"buy": "Buy", "sell": "Sell"}.get(side.lower(), side)
            orders.append(
                {
                    "side": side,
                    "price": Decimal(str(order.get("price", row.get("price", "0")))),
                    "sequence": int(sequence),
                }
            )
        return orders

    def place(
        self,
        user: int,
        side: str,
        order_type: str,
        volume: Decimal,
        price: Optional[Decimal] = None,
        post_only: bool = False,
    ) -> dict:
        self._client_seq += 1
        body = {
            "target": self.target,
            "side": side,
            "user_id": user,
            "type": order_type,
            "tif": "IOC" if order_type == "Market" else "GTC",
            "volume": fmt(volume),
            "volume_unit": "base",
            "post_only": post_only,
            "maker_fee_rate": "0",
            "taker_fee_rate": "0",
            "client_order_id": (
                f"spot-sim-{time.time_ns()}-{self._client_seq}"
            ),
        }
        if price is not None:
            body["price"] = fmt(price)
        return self.post("/api/v1/orders", body)

    def cancel_order(self, user: int, side: str, price: Decimal, sequence: int) -> None:
        self.post(
            "/api/v1/orders/cancel",
            {
                "user_id": user,
                "target": self.target,
                "side": side,
                "price": fmt(price),
                "sequence": sequence,
            },
        )


@dataclass
class Quote:
    side: str
    price: Decimal
    intent_id: str
    status_url: str
    sequence: Optional[int] = None
    state: str = "pending_submit"

    @property
    def live(self) -> bool:
        return self.state in ("open", "partially_filled")


class Simulator:
    def __init__(self, args: argparse.Namespace) -> None:
        self.args = args
        self.bff = Bff(args.bff, args.target, args.timeout)
        self.quotes: Dict[str, Quote] = {}
        self.next_side = "Buy"

    def cancel_existing_maker_orders(self) -> None:
        if self.args.dry_run:
            return
        try:
            orders = self.bff.open_orders(self.args.maker_user)
        except BffError as error:
            LOG.warning("cannot list existing maker orders: %s", error)
            return
        for order in orders:
            try:
                self.bff.cancel_order(
                    self.args.maker_user,
                    order["side"],
                    order["price"],
                    order["sequence"],
                )
                LOG.info(
                    "cancel existing maker %s @ %s seq=%s",
                    order["side"],
                    order["price"],
                    order["sequence"],
                )
            except BffError as error:
                LOG.warning("cancel existing maker order: %s", error)

    def quote_from_response(
        self, side: str, price: Decimal, response: dict
    ) -> Quote:
        intent_id = str(response.get("intent_id") or "")
        status_url = str(response.get("status_url") or "")
        if not status_url and intent_id:
            query = urllib.parse.urlencode({"target": self.args.target})
            status_url = f"/api/v1/orders/{intent_id}?{query}"
        sequence = response.get("sequence")
        state = str(response.get("state") or "pending_submit")
        if sequence is not None and not intent_id:
            # The inline path returns an already-applied order.
            state = "filled" if response.get("events") else "open"
        return Quote(
            side=side,
            price=price,
            intent_id=intent_id,
            status_url=status_url,
            sequence=int(sequence) if sequence is not None else None,
            state=state,
        )

    def place_quote(self, side: str, price: Decimal) -> Quote:
        if self.args.dry_run:
            return Quote(side, price, "", "", state="dry_run")
        response = self.bff.place(
            self.args.maker_user,
            side,
            "Limit",
            self.args.size,
            price=price,
            post_only=True,
        )
        return self.quote_from_response(side, price, response)

    def refresh_quotes(self) -> None:
        for side, quote in list(self.quotes.items()):
            if quote.state == "dry_run":
                continue
            if quote.status_url:
                try:
                    status = self.bff.get(quote.status_url)
                except BffError as error:
                    LOG.warning("quote status %s: %s", side, error)
                    continue
                quote.state = str(status.get("state", quote.state))
                if quote.live:
                    sequence = status.get("engine_sequence", quote.sequence)
                    if sequence is not None:
                        quote.sequence = int(sequence)
            if quote.state in TERMINAL_STATES or (
                quote.state == "pending_submit" and not quote.status_url
            ):
                LOG.info("maker %s quote %s @ %s", side, quote.state, quote.price)
                del self.quotes[side]

    def desired_quotes(self) -> Dict[str, Decimal]:
        quotes: Dict[str, Decimal] = {}
        for level in range(self.args.levels):
            offset = self.args.spread + self.args.step * level
            bid = q_price(self.args.price - offset)
            ask = q_price(self.args.price + offset)
            if bid > 0:
                quotes[f"buy{level}"] = bid
            quotes[f"sell{level}"] = ask
        return quotes

    def cancel_quotes(self) -> None:
        for quote in list(self.quotes.values()):
            if quote.live and quote.sequence is not None:
                try:
                    self.bff.cancel_order(
                        self.args.maker_user,
                        quote.side,
                        quote.price,
                        quote.sequence,
                    )
                except BffError as error:
                    LOG.warning(
                        "cancel %s @ %s: %s", quote.side, quote.price, error
                    )
        self.quotes.clear()

    def sync_quotes(self) -> None:
        self.refresh_quotes()
        if any(quote.state == "pending_submit" for quote in self.quotes.values()):
            return
        desired = self.desired_quotes()
        missing = [key for key in desired if key not in self.quotes]
        extra = [key for key in self.quotes if key not in desired]
        if not missing and not extra:
            return
        if extra:
            self.cancel_quotes()
            for key, price in desired.items():
                side = "Buy" if key.startswith("buy") else "Sell"
                self.quotes[key] = self.place_quote(side, price)
            LOG.info(
                "maker ladder reset levels=%d bid0=%s ask0=%s (ref=%s)",
                self.args.levels,
                desired.get("buy0"),
                desired.get("sell0"),
                self.args.price,
            )
            return
        for key in missing:
            side = "Buy" if key.startswith("buy") else "Sell"
            self.quotes[key] = self.place_quote(side, desired[key])
            LOG.info("maker refill %s @ %s", side, desired[key])

    def trade(self) -> None:
        self.refresh_quotes()
        side = self.next_side
        self.next_side = "Sell" if side == "Buy" else "Buy"
        opposite = "Sell" if side == "Buy" else "Buy"
        maker_sides = {quote.side for quote in self.quotes.values() if quote.live}
        if not self.args.dry_run and opposite not in maker_sides:
            LOG.info("maker %s side not live; trade skipped", opposite)
            return
        if self.args.dry_run:
            LOG.info(
                "taker %s %s @ market (ref=%s)",
                side,
                self.args.size,
                self.args.price,
            )
            return
        response = self.bff.place(
            self.args.taker_user,
            side,
            "Market",
            self.args.size,
        )
        quote = self.quote_from_response(side, Decimal("0"), response)
        if not quote.status_url:
            LOG.info(
                "taker %s %s @ market -> %s",
                side,
                self.args.size,
                quote.state,
            )
            return
        deadline = time.monotonic() + self.args.order_wait
        state = quote.state
        while time.monotonic() < deadline:
            try:
                status = self.bff.get(quote.status_url)
            except BffError as error:
                LOG.warning("taker status: %s", error)
                break
            state = str(status.get("state", state))
            if state in TERMINAL_STATES:
                break
            time.sleep(0.25)
        LOG.info("taker %s %s @ market -> %s", side, self.args.size, state)

    def log_balances(self) -> None:
        for user in (self.args.maker_user, self.args.taker_user):
            try:
                balances = self.bff.assets(user)
            except BffError as error:
                LOG.warning("user %s balances: %s", user, error)
                continue
            LOG.info(
                "user %s spot free BTC=%s USDT=%s",
                user,
                balances.get("BTC", "0"),
                balances.get("USDT", "0"),
            )

    def run_once(self) -> None:
        self.cancel_existing_maker_orders()
        self.log_balances()
        self.sync_quotes()
        if self.args.dry_run:
            self.trade()
            return
        time.sleep(1.2)
        self.refresh_quotes()
        self.trade()

    def run(self) -> None:
        self.cancel_existing_maker_orders()
        self.log_balances()
        last_trade = 0.0
        while True:
            try:
                self.sync_quotes()
                now = time.monotonic()
                if now - last_trade >= self.args.trade_every:
                    last_trade = now
                    self.trade()
            except BffError as error:
                LOG.warning("simulator step failed: %s", error)
            time.sleep(self.args.interval)


def parse_args(argv: List[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bff", default="http://127.0.0.1:24900")
    parser.add_argument("--target", default="btcusdt")
    parser.add_argument(
        "--price",
        default="60000",
        help="reference mid for the ladder; spot has no mark source",
    )
    parser.add_argument("--maker-user", type=int, default=1)
    parser.add_argument("--taker-user", type=int, default=2)
    parser.add_argument("--size", default="0.001", help="volume per ladder level")
    parser.add_argument("--levels", type=int, default=6, help="price levels per side")
    parser.add_argument(
        "--spread", default="10", help="top quote distance from the reference"
    )
    parser.add_argument(
        "--step", default="10", help="price distance between ladder levels"
    )
    parser.add_argument(
        "--requote", default="20", help="accepted for parity with perp-sim"
    )
    parser.add_argument("--trade-every", type=float, default=3.0)
    parser.add_argument("--interval", type=float, default=1.0)
    parser.add_argument("--order-wait", type=float, default=8.0)
    parser.add_argument("--timeout", type=float, default=10.0)
    parser.add_argument("--once", action="store_true")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--verbose", action="store_true")
    args = parser.parse_args(argv)
    args.price = q_price(Decimal(args.price))
    args.size = q_qty(Decimal(args.size))
    args.spread = Decimal(args.spread)
    args.step = Decimal(args.step)
    if args.price <= 0:
        parser.error("--price must be positive")
    if args.size <= 0:
        parser.error("--size must be positive")
    if args.levels < 1:
        parser.error("--levels must be at least 1")
    if args.spread <= 0 or args.step <= 0:
        parser.error("--spread and --step must be positive")
    if args.price - (args.spread + args.step * (args.levels - 1)) <= 0:
        parser.error("the bid ladder would reach a non-positive price")
    return args


def main(argv: List[str]) -> int:
    args = parse_args(argv)
    logging.basicConfig(
        level=logging.DEBUG if args.verbose else logging.INFO,
        format="%(asctime)s %(levelname)s %(message)s",
        datefmt="%H:%M:%S",
    )
    simulator = Simulator(args)
    try:
        if args.once:
            simulator.run_once()
        else:
            simulator.run()
    except KeyboardInterrupt:
        LOG.info("stopped")
    except BffError as error:
        LOG.error("simulator stopped: %s", error)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
