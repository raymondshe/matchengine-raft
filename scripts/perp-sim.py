#!/usr/bin/env python3
"""Generate a two-sided perpetual ladder and positions around the live mark.

The simulator is a lab client of the order-system BFF and the public mark
feed. It keeps a maker user quoted on both sides of the mark with `--levels`
price levels per side, and sends small market orders from a taker user so the
terminal shows a live book with depth, trades and positions. Every price is
derived from the current mark, so the ladder stays inside the instrument price
band even when the external market moves. If a lab book has drifted far from
the external mark (a stale seed or earlier test orders), the simulator quotes
around the live book mid instead so its post-only levels do not cross.

Example (live OrbStack services):

    python3 scripts/perp-sim.py \
      --bff http://orders.match-eu-1.example \
      --mark-url http://terminal.match-eu-1.example/md/ready \
      --maker-user 1 --taker-user 2 \
      --levels 6 --spread 10 --step 10 --size 0.001 \
      --max-position 0.005 --requote 20 --trade-every 3

Run it with `--dry-run --once` first to inspect the mark and the planned
ladder. The script never touches the spot book; it only funds a user's perp
collateral from their spot USDT through the BFF's wallet-transfer endpoint.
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

LOG = logging.getLogger("perp-sim")
PRICE_TICK = Decimal("0.01")
QTY_TICK = Decimal("0.0001")


def fmt(value: Decimal) -> str:
    """Format a Decimal without scientific notation for JSON."""
    return format(value, "f")


def q_price(value: Decimal) -> Decimal:
    return value.quantize(PRICE_TICK, rounding=ROUND_HALF_UP)


def q_qty(value: Decimal) -> Decimal:
    return value.quantize(QTY_TICK, rounding=ROUND_HALF_UP)


class BffError(RuntimeError):
    pass


class Bff:
    def __init__(self, base: str, target: str, spot_target: str, timeout: float) -> None:
        self.base = base.rstrip("/")
        self.target = target
        self.spot_target = spot_target
        self.timeout = timeout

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

    def targets(self) -> List[dict]:
        return self.get("/api/v1/backends").get("targets") or []

    def book(self, user: int) -> tuple:
        """Return the live best bid/ask, if the target has a book."""
        query = urllib.parse.urlencode({"target": self.target, "limit": 1})
        data = self.get(f"/api/v1/book?{query}")
        depth = data.get("depth") or {}
        bids = [
            Decimal(str(row["price"]))
            for row in depth.get("bids") or []
            if row.get("price") not in (None, "", "0")
        ]
        asks = [
            Decimal(str(row["price"]))
            for row in depth.get("asks") or []
            if row.get("price") not in (None, "", "0")
        ]
        return (max(bids) if bids else None, min(asks) if asks else None)

    def mark(self, mark_url: str, symbol: str) -> Optional[Decimal]:
        _, data = self._request("GET", mark_url)
        if "symbols" in data:
            entry = (data.get("symbols") or {}).get(symbol) or {}
            view = entry.get("mark") or {}
            if not view.get("healthy", False):
                return None
            raw = view.get("mark")
        else:
            if not data.get("healthy", False):
                return None
            raw = data.get("mark")
        if raw in (None, "", "0"):
            return None
        value = Decimal(str(raw))
        return value if value > 0 else None

    def _assets(self, product: str, user: int) -> Dict[str, Decimal]:
        query = urllib.parse.urlencode({"product": product, "user_id": user})
        data = self.get(f"/api/v1/assets?{query}")
        balances: Dict[str, Decimal] = {}
        for balance in data.get("balances") or []:
            asset = balance.get("asset")
            if asset:
                balances[asset] = Decimal(str(balance.get("free", "0")))
        return balances

    def perp_free(self, user: int) -> Decimal:
        return self._assets(self.target, user).get("USDT", Decimal("0"))

    def spot_free(self, user: int) -> Decimal:
        return self._assets(self.spot_target, user).get("USDT", Decimal("0"))

    def positions(self, user: int) -> List[dict]:
        query = urllib.parse.urlencode({"target": self.target, "user_id": user})
        return self.get(f"/api/v1/perp/positions?{query}") or []

    def position_size(self, user: int) -> Decimal:
        size = Decimal("0")
        for row in self.positions(user):
            position = row.get("position") or {}
            size += Decimal(str(position.get("size", "0")))
        return size

    def transfer_to_perp(self, user: int, amount: Decimal, client_id: str) -> None:
        self.post(
            "/api/v1/wallet/transfer",
            {
                "user_id": user,
                "target": self.target,
                "direction": "deposit",
                "amount": fmt(amount),
                "client_transfer_id": client_id,
            },
        )

    def place(
        self,
        user: int,
        side: str,
        order_type: str,
        volume: Decimal,
        leverage: int,
        price: Optional[Decimal] = None,
        post_only: bool = False,
        reduce_only: bool = False,
    ) -> dict:
        body = {
            "side": side,
            "user_id": user,
            "target": self.target,
            "leverage": leverage,
            "type": order_type,
            "tif": "IOC" if order_type == "Market" else "GTC",
            "volume": fmt(volume),
            "volume_unit": "base",
            "post_only": post_only,
            "reduce_only": reduce_only,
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

    def cancel(self, user: int, quote: "Quote") -> None:
        if quote.sequence is None:
            return
        self.cancel_order(user, quote.side, quote.price, quote.sequence)

    def open_orders(self, user: int) -> List[dict]:
        query = urllib.parse.urlencode({"symbol": self.target, "userId": user})
        data = self.get(f"/fapi/v1/openOrders?{query}")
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

    def intent_status(self, quote: "Quote") -> dict:
        if not quote.status_url:
            return {}
        return self.get(quote.status_url)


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


TERMINAL_STATES = {"filled", "cancelled", "rejected", "expired", "unknown"}


class Simulator:
    def __init__(self, args: argparse.Namespace) -> None:
        self.args = args
        self.bff = Bff(args.bff, args.target, args.spot_target, args.timeout)
        self.quotes: Dict[str, Quote] = {}
        self.last_quote_mark: Optional[Decimal] = None
        self.last_trade = 0.0
        self.next_side = "Buy"
        self.opening = True
        self.last_top_up = 0.0

    def cancel_existing_maker_orders(self) -> None:
        if self.args.dry_run:
            return
        try:
            orders = self.bff.open_orders(self.args.maker_user)
        except BffError as error:
            LOG.warning("cannot list existing maker orders: %s", error)
            return
        pending_amend = 0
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
                message = str(error)
                if "amend_pending" in message:
                    pending_amend += 1
                elif "order_not_found" in message:
                    LOG.debug(
                        "existing maker order seq=%s is already gone",
                        order["sequence"],
                    )
                else:
                    LOG.warning(
                        "cancel existing maker order seq=%s: %s",
                        order["sequence"],
                        error,
                    )
        if pending_amend:
            LOG.info(
                "%d existing maker order(s) have a pending amend; leaving them in the book",
                pending_amend,
            )

    def ensure_collateral(self) -> None:
        for user in (self.args.maker_user, self.args.taker_user):
            free = self.bff.perp_free(user)
            if self.args.dry_run:
                spot = self.bff.spot_free(user)
                if spot == 0:
                    LOG.info(
                        "user %s perp free %.2f; spot USDT is not listed on %s (dry run)",
                        user,
                        free,
                        self.args.spot_target,
                    )
                else:
                    LOG.info(
                        "user %s perp free %.2f spot free %.2f (dry run)",
                        user,
                        free,
                        spot,
                    )
                continue
            if free >= self.args.min_collateral:
                LOG.info("user %s perp free %.2f USDT", user, free)
                continue
            spot = self.bff.spot_free(user)
            if 0 < spot < self.args.fund:
                LOG.warning(
                    "user %s has only %.2f spot USDT; the bridge may reject a %.2f top-up",
                    user,
                    spot,
                    self.args.fund,
                )
            LOG.info(
                "user %s perp free %.2f < %.2f; depositing %.2f from spot",
                user,
                free,
                self.args.min_collateral,
                self.args.fund,
            )
            # A spot target only lists its base/quote assets, so a missing
            # USDT row is not proof of a zero balance. Let the BFF validate
            # the transfer. The 5-minute key makes a retry idempotent.
            client_id = f"perp-sim-topup-{user}-{int(time.time() // 300)}"
            try:
                self.bff.transfer_to_perp(user, self.args.fund, client_id)
            except BffError as error:
                LOG.warning("user %s wallet transfer failed: %s", user, error)
                continue
            deadline = time.monotonic() + self.args.fund_wait
            while time.monotonic() < deadline:
                time.sleep(0.5)
                if self.bff.perp_free(user) >= self.args.min_collateral:
                    break
            LOG.info("user %s perp free %.2f USDT", user, self.bff.perp_free(user))

    def refresh_quotes(self) -> None:
        for side, quote in list(self.quotes.items()):
            try:
                status = self.bff.intent_status(quote)
            except BffError as error:
                LOG.warning("quote status %s: %s", side, error)
                continue
            if not status:
                continue
            quote.state = status.get("state", quote.state)
            if quote.live:
                quote.sequence = status.get("engine_sequence", quote.sequence)
            elif quote.state in TERMINAL_STATES:
                LOG.info("maker %s quote %s @ %s", side, quote.state, quote.price)
                del self.quotes[side]

    def desired_quotes(self, mark: Decimal) -> Dict[str, Decimal]:
        quotes: Dict[str, Decimal] = {}
        for level in range(self.args.levels):
            offset = self.args.spread + self.args.step * level
            bid = q_price(mark - offset)
            ask = q_price(mark + offset)
            if bid > 0:
                quotes[f"buy{level}"] = bid
            quotes[f"sell{level}"] = ask
        return quotes

    def cancel_quotes(self) -> None:
        for quote in list(self.quotes.values()):
            if quote.live:
                try:
                    self.bff.cancel(self.args.maker_user, quote)
                except BffError as error:
                    LOG.warning("cancel %s @ %s: %s", quote.side, quote.price, error)
        self.quotes.clear()

    def sync_quotes(self, mark: Decimal) -> None:
        self.refresh_quotes()
        if any(quote.state == "pending_submit" for quote in self.quotes.values()):
            # Wait for the previous ladder to bind before cancelling it; a
            # pending order cannot be addressed by its engine sequence yet.
            return
        try:
            best_bid, best_ask = self.bff.book(self.args.maker_user)
        except BffError as error:
            LOG.debug("book read failed; quoting around the mark: %s", error)
            best_bid, best_ask = None, None
        reference = mark
        if best_bid is not None and best_ask is not None:
            mid = (best_bid + best_ask) / 2
            # A stale/scratched lab book can sit far from the external mark.
            # Quoting around the mark would cross the book and every post-only
            # level would be rejected, so use the book mid in that case.
            if abs(mid - mark) > max(Decimal("1"), mark * Decimal("0.005")):
                LOG.info(
                    "book mid %s differs from mark %s; quoting around the book",
                    mid,
                    mark,
                )
                reference = mid
        desired = self.desired_quotes(reference)
        if best_bid is not None:
            for key, price in list(desired.items()):
                if key.startswith("sell") and price <= best_bid:
                    desired[key] = q_price(best_bid + PRICE_TICK)
        if best_ask is not None:
            for key, price in list(desired.items()):
                if key.startswith("buy") and price >= best_ask:
                    desired[key] = q_price(best_ask - PRICE_TICK)
        moved = (
            self.last_quote_mark is None
            or abs(reference - self.last_quote_mark) >= self.args.requote
        )
        missing = [key for key in desired if key not in self.quotes]
        extra = [key for key in self.quotes if key not in desired]
        if not moved and not missing and not extra:
            return
        if moved or extra:
            self.cancel_quotes()
            for key, price in desired.items():
                side = "Buy" if key.startswith("buy") else "Sell"
                self.quotes[key] = self.place_quote(side, price)
            self.last_quote_mark = reference
            LOG.info(
                "maker ladder levels=%d bid0=%s ask0=%s (reference=%s mark=%s)",
                self.args.levels,
                desired.get("buy0"),
                desired.get("sell0"),
                reference,
                mark,
            )
            return
        for key in missing:
            side = "Buy" if key.startswith("buy") else "Sell"
            self.quotes[key] = self.place_quote(side, desired[key])
            LOG.info(
                "maker refill %s @ %s (levels=%d)",
                side,
                desired[key],
                self.args.levels,
            )

    def place_quote(self, side: str, price: Decimal) -> Quote:
        if self.args.dry_run:
            return Quote(side, price, "", "", state="dry_run")
        response = self.bff.place(
            self.args.maker_user,
            side,
            "Limit",
            self.args.size,
            self.args.leverage,
            price=price,
            post_only=True,
        )
        quote = Quote(
            side=side,
            price=price,
            intent_id=str(response.get("intent_id", "")),
            status_url=response.get("status_url", ""),
        )
        if not quote.status_url and quote.intent_id:
            query = urllib.parse.urlencode({"target": self.args.target})
            quote.status_url = f"/api/v1/orders/{quote.intent_id}?{query}"
        # Submit asynchronously: the dispatcher opens many levels faster than
        # sequential status waits would allow. `refresh_quotes` adopts the
        # sequence on the next pass.
        return quote

    def trade(self, mark: Decimal) -> None:
        self.refresh_quotes()
        position = self.bff.position_size(self.args.taker_user)
        if position == 0:
            self.opening = True
            side = self.next_side
            volume = self.args.size
            reduce_only = False
            action = "open"
        elif self.opening and abs(position) < self.args.max_position:
            side = "Buy" if position > 0 else "Sell"
            remaining = self.args.max_position - abs(position)
            volume = q_qty(min(self.args.size, remaining))
            reduce_only = False
            action = "add"
        else:
            if self.opening:
                self.opening = False
                self.next_side = "Sell" if position > 0 else "Buy"
            side = "Sell" if position > 0 else "Buy"
            volume = q_qty(min(self.args.size, abs(position)))
            reduce_only = True
            action = "close"
        if volume <= 0:
            return
        opposite = "Sell" if side == "Buy" else "Buy"
        maker_sides = {quote.side for quote in self.quotes.values() if quote.live}
        if not self.args.dry_run and opposite not in maker_sides:
            LOG.info("maker %s side not live; trade skipped", opposite)
            return
        if self.args.dry_run:
            LOG.info(
                "taker %s %s %s @ market mark=%s position=%s",
                action,
                side,
                volume,
                mark,
                position,
            )
            return
        response = self.bff.place(
            self.args.taker_user,
            side,
            "Market",
            volume,
            self.args.leverage,
            reduce_only=reduce_only,
        )
        quote = Quote(
            side=side,
            price=Decimal("0"),
            intent_id=str(response.get("intent_id", "")),
            status_url=response.get("status_url", ""),
        )
        if not quote.status_url and quote.intent_id:
            query = urllib.parse.urlencode({"target": self.args.target})
            quote.status_url = f"/api/v1/orders/{quote.intent_id}?{query}"
        deadline = time.monotonic() + self.args.order_wait
        state = "pending_submit"
        while time.monotonic() < deadline:
            try:
                status = self.bff.intent_status(quote)
            except BffError as error:
                LOG.warning("taker status: %s", error)
                break
            state = status.get("state", state)
            if state in TERMINAL_STATES:
                break
            time.sleep(0.25)
        LOG.info(
            "taker %s %s %s @ market -> %s (position was %s, mark %s)",
            action,
            side,
            volume,
            state,
            position,
            mark,
        )

    def run_once(self) -> None:
        try:
            mark = self.bff.mark(self.args.mark_url, self.args.symbol)
        except BffError as error:
            LOG.warning("mark fetch failed: %s", error)
            return
        if mark is None:
            LOG.warning("mark unavailable or unhealthy; nothing to do")
            return
        self.cancel_existing_maker_orders()
        self.ensure_collateral()
        self.sync_quotes(mark)
        if self.args.dry_run:
            self.trade(mark)
            return
        time.sleep(1.2)
        self.refresh_quotes()
        self.trade(mark)

    def run(self) -> None:
        self.cancel_existing_maker_orders()
        self.ensure_collateral()
        while True:
            try:
                mark = self.bff.mark(self.args.mark_url, self.args.symbol)
            except BffError as error:
                LOG.warning("mark fetch failed: %s", error)
                time.sleep(self.args.interval)
                continue
            if mark is None:
                LOG.warning("mark unavailable or unhealthy; waiting")
                time.sleep(self.args.interval)
                continue
            try:
                self.sync_quotes(mark)
                now = time.monotonic()
                if now - self.last_trade >= self.args.trade_every:
                    self.last_trade = now
                    self.trade(mark)
                if now - self.last_top_up >= self.args.fund_check:
                    self.last_top_up = now
                    self.ensure_collateral()
            except BffError as error:
                LOG.warning("simulator step failed: %s", error)
            time.sleep(self.args.interval)


def parse_args(argv: List[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bff", default="http://orders.match-eu-1.example")
    parser.add_argument(
        "--mark-url",
        default="http://terminal.match-eu-1.example/md/ready",
        help="/md/ready (symbols[symbol].mark) or /v1/mark/1 (mark)",
    )
    parser.add_argument("--symbol", default="btcusdt-perp")
    parser.add_argument("--target", default="btcusdt-perp")
    parser.add_argument(
        "--spot-target",
        default="",
        help="spot target used for collateral; defaults to the first configured spot target",
    )
    parser.add_argument("--maker-user", type=int, default=1)
    parser.add_argument("--taker-user", type=int, default=2)
    parser.add_argument("--size", default="0.001", help="volume per ladder level")
    parser.add_argument("--max-position", default="0.01")
    parser.add_argument("--leverage", type=int, default=10)
    parser.add_argument("--levels", type=int, default=5, help="price levels per side")
    parser.add_argument("--spread", default="10", help="top quote distance from the mark, in quote units")
    parser.add_argument("--step", default="10", help="price distance between ladder levels")
    parser.add_argument("--requote", default="20", help="re-quote the ladder after the mark moves this many units")
    parser.add_argument("--trade-every", type=float, default=5.0)
    parser.add_argument("--interval", type=float, default=1.0)
    parser.add_argument("--fund", default="500", help="spot -> perp top-up in USDT")
    parser.add_argument("--min-collateral", default="120")
    parser.add_argument("--fund-wait", type=float, default=30.0)
    parser.add_argument("--fund-check", type=float, default=30.0)
    parser.add_argument("--order-wait", type=float, default=8.0)
    parser.add_argument("--timeout", type=float, default=10.0)
    parser.add_argument("--once", action="store_true")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--verbose", action="store_true")
    args = parser.parse_args(argv)
    args.size = q_qty(Decimal(args.size))
    args.max_position = q_qty(Decimal(args.max_position))
    args.spread = Decimal(args.spread)
    args.step = Decimal(args.step)
    args.requote = Decimal(args.requote)
    args.fund = Decimal(args.fund)
    args.min_collateral = Decimal(args.min_collateral)
    if args.size <= 0 or args.max_position < args.size:
        parser.error("--size must be positive and --max-position >= --size")
    if args.levels < 1:
        parser.error("--levels must be at least 1")
    if args.spread <= 0 or args.step <= 0 or args.requote < 0:
        parser.error("--spread and --step must be positive and --requote non-negative")
    return args


def resolve_targets(args: argparse.Namespace) -> None:
    """Resolve the configured target ids against the BFF catalog.

    The quickstart has one spot target (`gbpusd`) and one perp target
    (`btcusdt-perp`); the production example has more. A stale
    `--spot-target` must not make the simulator look like it has no
    collateral.
    """
    bff = Bff(args.bff, args.target, args.spot_target, args.timeout)
    try:
        targets = bff.targets()
    except BffError as error:
        raise SystemExit(
            f"cannot read the BFF target catalog from {args.bff}: {error}\n"
            "For the OrbStack quickstart pass --bff http://127.0.0.1:8080"
        ) from error
    by_id = {target.get("id"): target for target in targets}
    perps = [target for target in targets if target.get("product") == "perpetual"]
    spots = [target for target in targets if target.get("product") == "spot"]
    if args.target not in by_id:
        if not perps:
            raise SystemExit(f"no perpetual target configured; BFF targets: {sorted(by_id)}")
        chosen = perps[0]
        LOG.info(
            "target %s is not configured; using %s", args.target, chosen.get("id")
        )
        args.target = chosen.get("id")
        args.symbol = chosen.get("market_data_symbol") or args.target
    if args.spot_target not in by_id or by_id[args.spot_target].get("product") != "spot":
        if spots:
            chosen = spots[0]
            LOG.info(
                "spot target %s is not configured; using %s",
                args.spot_target or "(default)",
                chosen.get("id"),
            )
            args.spot_target = chosen.get("id")
        else:
            LOG.warning("no spot target configured; wallet funding may be unavailable")
            args.spot_target = args.target
    LOG.info(
        "targets perp=%s spot=%s symbol=%s",
        args.target,
        args.spot_target,
        args.symbol,
    )


def main(argv: List[str]) -> int:
    args = parse_args(argv)
    logging.basicConfig(
        level=logging.DEBUG if args.verbose else logging.INFO,
        format="%(asctime)s %(levelname)s %(message)s",
        datefmt="%H:%M:%S",
    )
    resolve_targets(args)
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
