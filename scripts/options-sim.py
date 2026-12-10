#!/usr/bin/env python3
"""Keep a live options ladder and trade tape active through the order BFF.

The simulator is a lab client of the order-system options BFF. It quotes a
post-only maker ladder around the current pricer mark and sends alternating
taker IOC orders from a second user, so the terminal's options chart/book tab
shows a live book, BBO, trades, positions and order history.

Example (live OrbStack services):

    python3 scripts/options-sim.py \
      --bff http://orders.match-eu-1.example \
      --target QQQ-261225-630-C \
      --maker-user 1 --taker-user 2 \
      --levels 2 --size 1 --spread 0.20 --step 0.10 \
      --trade-every 2 --requote 3 --burst 2 --max-position 3

`--target` accepts a configured BFF target id (`qqq-630c`, `qqq-options`), a
contract symbol (`QQQ-261225-630-C`), or a strike alias (`qqq-500c`). The
symbol and alias forms are resolved through `/demo/api/backends` and the chain,
so an operator does not need to know the lab's ad-hoc target ids. The ladder
adds a small random jitter and a bounded random walk around the mark, and the
taker builds inventory up to `--max-position` before selling it down, so both
sides of the tape print.

Run it with `--dry-run --once` first to inspect the mark and the planned
ladder. The taker needs option premium; when its options collateral is low the
script deposits USD from the user's spot balance through the BFF's wallet
transfer endpoint. Pass `--fund 0` to disable that. Pass `--maker-only` to
quote liquidity without taker trades, for example to give a manual reduce-only
close a counterparty.
"""

import argparse
import json
import logging
import random
import re
import signal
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

LOG = logging.getLogger("options-sim")

LIVE_STATES = {"open", "partiallyfilled"}
TERMINAL_STATES = {"filled", "cancelled", "canceled", "rejected", "expired", "unknown"}


def fmt(value: Decimal) -> str:
    """Format a Decimal without scientific notation for JSON."""
    return format(value, "f")


def q(value: Decimal, tick: Decimal) -> Decimal:
    return value.quantize(tick, rounding=ROUND_HALF_UP)


def state_key(value: object) -> str:
    return str(value or "").replace("_", "").replace(" ", "").lower()


class BffError(RuntimeError):
    pass


class Bff:
    def __init__(self, base: str, target: str, timeout: float) -> None:
        self.base = base.rstrip("/")
        self.target = target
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

    def delete(self, path: str):
        return self._request("DELETE", path)[1]

    def contract(self) -> dict:
        query = urllib.parse.urlencode({"target": self.target})
        return self.get(f"/options/v1/contract?{query}")

    def backends(self) -> dict:
        return self.get("/demo/api/backends")

    def chain(self, target: str) -> List[dict]:
        query = urllib.parse.urlencode({"target": target, "limit": 500})
        data = self.get(f"/options/v1/chain?{query}")
        return data.get("contracts") or []

    def resolve_target(self, requested: str) -> str:
        """Resolve a BFF target id, a contract symbol, or a strike alias.

        The lab assigns ad-hoc ids such as `qqq-630c` or `qqq-options`, so an
        operator naturally types the contract name (`QQQ-261225-630-C`) or
        `qqq-500c` instead. The target catalog carries `options_contract` per
        id and the chain carries each symbol, which is enough to map either
        form onto the configured target.
        """
        requested = requested.strip()
        try:
            targets = [
                row
                for row in self.backends().get("targets") or []
                if str(row.get("product", "")).lower() == "options"
            ]
        except BffError:
            # An older BFF without the catalog still accepts a literal id.
            return requested
        if not targets:
            raise BffError("the BFF has no options targets")
        by_id = {str(row.get("id", "")): row for row in targets}
        if requested in by_id:
            return requested
        chain_target = next(
            (str(row["id"]) for row in targets if row.get("options_pricer")),
            str(targets[0]["id"]),
        )
        rows = self.chain(chain_target)
        wanted = requested.upper()
        row = next(
            (entry for entry in rows if str(entry.get("symbol", "")).upper() == wanted),
            None,
        )
        if row is None:
            match = re.fullmatch(r"([A-Z0-9]+)-(\d+(?:\.\d+)?)([CP])", wanted)
            if match:
                underlying, strike, right = match.groups()
                side = "CALL" if right == "C" else "PUT"
                matches = [
                    entry
                    for entry in rows
                    if str(entry.get("option_side", "")).upper() == side
                    and str(entry.get("symbol", "")).upper().startswith(underlying + "-")
                    and Decimal(str(entry.get("strike", "0"))) == Decimal(strike)
                ]
                if matches:
                    row = min(matches, key=lambda entry: int(entry.get("expiryTs") or 0))
        if row is None:
            examples = ", ".join(sorted(by_id)[:6])
            raise BffError(
                f"unknown options target or contract {requested!r}; pass a BFF target id "
                f"({examples}, ...) or a contract symbol such as QQQ-261225-630-C"
            )
        contract_id = int(row["contract"])
        target = next(
            (
                entry
                for entry in targets
                if int(entry.get("options_contract") or 0) == contract_id
            ),
            None,
        )
        if target is None:
            raise BffError(
                f"contract {contract_id} ({row.get('symbol')}) has no configured BFF target"
            )
        return str(target["id"])

    def mark(self) -> dict:
        query = urllib.parse.urlencode({"target": self.target})
        return self.get(f"/options/v1/mark?{query}")

    def account(self, user: int) -> dict:
        query = urllib.parse.urlencode(
            {"target": self.target, "user_id": user, "asset": "USD"}
        )
        data = self.get(f"/options/v1/account?{query}")
        return data.get("account") or {}

    def options_free(self, user: int) -> Decimal:
        return Decimal(str(self.account(user).get("available", "0")))

    def spot_assets(self, spot_target: str, user: int) -> Dict[str, Decimal]:
        query = urllib.parse.urlencode({"target": spot_target, "user_id": user})
        data = self.get(f"/demo/api/assets?{query}")
        balances: Dict[str, Decimal] = {}
        for balance in data.get("balances") or []:
            asset = balance.get("asset")
            if asset:
                balances[asset] = Decimal(str(balance.get("free", "0")))
        return balances

    def book(self) -> dict:
        query = urllib.parse.urlencode({"target": self.target, "limit": 20})
        return self.get(f"/demo/api/book?{query}")

    def positions(self, user: int) -> List[dict]:
        query = urllib.parse.urlencode({"target": self.target, "user_id": user})
        return self.get(f"/options/v1/positions?{query}") or []

    def position_size(self, user: int, contract_id: int) -> Decimal:
        size = Decimal("0")
        for row in self.positions(user):
            position = row.get("position") or {}
            if int(position.get("contract", 0)) != contract_id:
                continue
            size += Decimal(str(position.get("size", "0")))
        return size

    def orders(self, user: int, open_only: bool = False, limit: int = 128) -> List[dict]:
        query = urllib.parse.urlencode(
            {
                "target": self.target,
                "user_id": user,
                "open": str(open_only).lower(),
                "limit": limit,
            }
        )
        return self.get(f"/options/v1/orders?{query}") or []

    def order(self, order_id: str) -> dict:
        query = urllib.parse.urlencode({"target": self.target})
        data = self.get(f"/options/v1/orders/{order_id}?{query}")
        return data.get("order") or data

    def quote(
        self,
        user: int,
        side: str,
        price: Decimal,
        volume: int,
        reduce_only: bool,
        leverage: int,
    ) -> dict:
        query = urllib.parse.urlencode(
            {
                "target": self.target,
                "user_id": user,
                "side": side.lower(),
                "price": fmt(price),
                "volume": str(volume),
                "reduce_only": str(reduce_only).lower(),
                "margin_mode": "standard",
                "leverage": leverage,
            }
        )
        return self.get(f"/options/v1/margin/quote?{query}")

    def place(
        self,
        user: int,
        side: str,
        price: Decimal,
        volume: int,
        *,
        tif: str,
        post_only: bool,
        reduce_only: bool,
        expected_risk_epoch: int,
        leverage: int,
        client_order_id: str,
    ) -> dict:
        body = {
            "user_id": user,
            "target": self.target,
            "side": side,
            "price": fmt(price),
            "volume": str(volume),
            "margin_mode": "standard",
            "leverage": leverage,
            "tif": tif,
            "post_only": post_only,
            "reduce_only": reduce_only,
            "client_order_id": client_order_id,
            "wait_ms": 0,
        }
        if expected_risk_epoch:
            body["expected_risk_epoch"] = expected_risk_epoch
        return self.post("/options/v1/orders", body)

    def cancel(self, order_id: str) -> None:
        query = urllib.parse.urlencode({"target": self.target})
        self.delete(f"/options/v1/orders/{order_id}?{query}")

    def transfer_to_options(self, user: int, amount: Decimal) -> None:
        self.post(
            "/demo/api/wallet/transfer",
            {
                "user_id": user,
                "target": self.target,
                "from": "spot",
                "to": "options",
                "amount": fmt(amount),
                "client_transfer_id": f"options-sim-fund-{time.time_ns()}",
            },
        )


@dataclass
class Quote:
    side: str
    price: Decimal
    volume: int
    order_id: str
    state: str = "pending"
    filled: Decimal = Decimal("0")
    engine_sequence: Optional[int] = None

    @property
    def live(self) -> bool:
        return state_key(self.state) in LIVE_STATES


class Simulator:
    def __init__(self, args: argparse.Namespace) -> None:
        self.args = args
        self.bff = Bff(args.bff, args.target, args.timeout)
        self.stop = False
        self.contract: dict = {}
        self.tick = Decimal("0.01")
        self.qty_tick = Decimal("1")
        self.multiplier = Decimal("100")
        self.contract_id = 0
        self.leverage = args.leverage
        self.ladder: List[Quote] = []
        self.seq = 0
        self.rng = random.Random(args.seed)
        self.center_offset = Decimal("0")
        self.taker_adding = True

    # ---- lifecycle -----------------------------------------------------
    def load_contract(self) -> None:
        resolved = self.bff.resolve_target(self.args.target)
        if resolved != self.args.target:
            LOG.info("resolved %s -> options target %s", self.args.target, resolved)
            self.args.target = resolved
            self.bff.target = resolved
        self.contract = self.bff.contract()
        self.contract_id = int(self.contract.get("contractId", 0))
        self.tick = Decimal(str(self.contract.get("priceTick", "0.01")))
        self.qty_tick = Decimal(str(self.contract.get("qtyStep", "1")))
        self.multiplier = Decimal(str(self.contract.get("multiplier", "100")))
        max_leverage = int(self.contract.get("maxLeverage", 5))
        self.leverage = max(1, min(self.args.leverage, max_leverage))
        status = str(self.contract.get("status", "")).lower()
        if status and status != "trading":
            raise BffError(f"contract {self.args.target} is {status}, not trading")
        LOG.info(
            "target=%s contract=%s symbol=%s tick=%s qty=%s multiplier=%s status=%s",
            self.args.target,
            self.contract_id,
            self.contract.get("symbol"),
            fmt(self.tick),
            fmt(self.qty_tick),
            fmt(self.multiplier),
            self.contract.get("status"),
        )

    def next_client_id(self, kind: str) -> str:
        self.seq += 1
        return f"options-sim-{kind}-{time.time_ns()}-{self.seq}"

    def ensure_funded(self, user: int, minimum: Decimal) -> bool:
        free = self.bff.options_free(user)
        if free >= minimum:
            return True
        if self.args.fund <= 0:
            LOG.warning(
                "user %s options free %s < %s and funding is disabled",
                user,
                fmt(free),
                fmt(minimum),
            )
            return False
        spot = self.bff.spot_assets(self.args.spot_target, user)
        available = spot.get(self.args.asset, Decimal("0"))
        amount = min(self.args.fund, available)
        if amount <= 0:
            LOG.warning(
                "user %s has no spot %s to fund options (free=%s)",
                user,
                self.args.asset,
                fmt(free),
            )
            return False
        LOG.info(
            "user %s options free %s < %s; depositing %s %s from spot",
            user,
            fmt(free),
            fmt(minimum),
            fmt(amount),
            self.args.asset,
        )
        try:
            self.bff.transfer_to_options(user, amount)
        except BffError as error:
            LOG.warning("options funding failed for user %s: %s", user, error)
            return False
        deadline = time.monotonic() + self.args.fund_wait
        target = free + amount - Decimal("0.01")
        while time.monotonic() < deadline:
            time.sleep(0.25)
            try:
                if self.bff.options_free(user) >= target:
                    LOG.info("user %s options collateral now %s", user, self.bff.options_free(user))
                    return True
            except BffError:
                pass
        LOG.warning("user %s funding did not settle within %ss", user, self.args.fund_wait)
        return False

    # ---- order helpers -------------------------------------------------
    def wait_order(self, order_id: str, *, terminal_only: bool = False) -> dict:
        deadline = time.monotonic() + self.args.order_wait
        last: dict = {}
        while time.monotonic() < deadline:
            try:
                last = self.bff.order(order_id)
            except BffError as error:
                LOG.debug("order %s poll failed: %s", order_id, error)
                time.sleep(0.2)
                continue
            state = state_key(last.get("state"))
            if state in TERMINAL_STATES:
                return last
            if not terminal_only and state in LIVE_STATES:
                return last
            time.sleep(0.2)
        return last

    def place(
        self,
        user: int,
        side: str,
        price: Decimal,
        volume: int,
        *,
        tif: str,
        post_only: bool,
        reduce_only: bool,
        expected_risk_epoch: int,
        kind: str,
    ) -> Optional[dict]:
        try:
            response = self.bff.place(
                user,
                side,
                price,
                volume,
                tif=tif,
                post_only=post_only,
                reduce_only=reduce_only,
                expected_risk_epoch=expected_risk_epoch,
                leverage=self.leverage,
                client_order_id=self.next_client_id(kind),
            )
        except BffError as error:
            LOG.warning("%s %s x%s @ %s rejected: %s", side, self.args.target, volume, fmt(price), error)
            return None
        order_id = str(response.get("order_id") or response.get("intent_id") or "")
        if not order_id:
            LOG.warning("place response has no order id: %s", response)
            return None
        order = self.wait_order(order_id, terminal_only=not post_only)
        state = state_key(order.get("state"))
        if state in TERMINAL_STATES and state not in {"filled"}:
            if not post_only and state in {"cancelled", "canceled", "expired"}:
                LOG.info(
                    "taker %s x%s @ %s not filled (%s)",
                    side,
                    volume,
                    fmt(price),
                    order.get("state"),
                )
            else:
                LOG.warning(
                    "%s %s x%s @ %s ended %s",
                    side,
                    self.args.target,
                    volume,
                    fmt(price),
                    order.get("state"),
                )
            return None
        LOG.info(
            "%s %s x%s @ %s -> %s (%s)",
            "maker" if post_only else "taker",
            side,
            volume,
            fmt(price),
            order.get("state"),
            order_id,
        )
        return order

    def cancel_maker_orders(self) -> None:
        for _ in range(10):
            try:
                orders = self.bff.orders(self.args.maker_user, open_only=True, limit=128)
            except BffError as error:
                LOG.warning("cannot read maker orders: %s", error)
                return
            current = [
                row
                for row in orders
                if int((row.get("order") or row).get("contract", 0)) == self.contract_id
            ]
            if not current:
                return
            for row in current:
                order = row.get("order") or row
                order_id = str(order.get("id", ""))
                if not order_id:
                    continue
                try:
                    self.bff.cancel(order_id)
                except BffError as error:
                    LOG.debug("cancel %s: %s", order_id, error)
            time.sleep(0.2)
        LOG.warning("maker orders are still open after cancellation retries")

    # ---- ladder --------------------------------------------------------
    def best(self, side: str) -> Optional[Quote]:
        rows = [quote for quote in self.ladder if quote.side == side and quote.live]
        if not rows:
            return None
        return max(rows, key=lambda quote: quote.price) if side == "Buy" else min(
            rows, key=lambda quote: quote.price
        )

    def place_ladder(self, mark: dict) -> List[Quote]:
        if not mark.get("healthy", False):
            LOG.warning("mark is not healthy: %s", mark.get("healthy"))
            return []
        mark_price = Decimal(str(mark.get("markPrice", "0")))
        if mark_price <= 0:
            LOG.warning("mark is zero")
            return []
        low = Decimal(str(mark.get("lowPriceLimit", "0") or "0"))
        high = Decimal(str(mark.get("highPriceLimit", "0") or "0"))
        excluded = {
            quote.engine_sequence
            for quote in self.ladder
            if quote.engine_sequence is not None
        }
        self.cancel_maker_orders()
        self.ladder = []
        try:
            book = self.bff.book()
        except BffError as error:
            LOG.debug("book read failed: %s", error)
            book = {}

        def top(rows: List[dict], pick) -> Decimal:
            prices = []
            for row in rows or []:
                order = row.get("order") or {}
                # Ignore the ladder just cancelled by id: a manual order by the
                # same user must still block a crossing post-only quote.
                if int(order.get("sequence") or 0) in excluded:
                    continue
                price = Decimal(str(order.get("price", "0")))
                if price > 0:
                    prices.append(price)
            return pick(prices) if prices else Decimal("0")

        best_bid = top(book.get("bids") or [], max)
        best_ask = top(book.get("asks") or [], min)

        if self.args.drift > 0:
            step = Decimal(
                str(self.rng.uniform(-float(self.args.drift), float(self.args.drift)))
            )
            self.center_offset = max(
                -self.args.drift, min(self.args.drift, self.center_offset + step)
            )
        center = mark_price + self.center_offset
        if center <= 0:
            center = mark_price
        for level in range(max(1, self.args.levels)):
            jitter_bid = Decimal("0")
            jitter_ask = Decimal("0")
            if self.args.jitter > 0:
                jitter_bid = Decimal(
                    str(self.rng.uniform(-float(self.args.jitter), float(self.args.jitter)))
                )
                jitter_ask = Decimal(
                    str(self.rng.uniform(-float(self.args.jitter), float(self.args.jitter)))
                )
            bid = q(center - self.args.spread - self.args.step * level + jitter_bid, self.tick)
            ask = q(center + self.args.spread + self.args.step * level + jitter_ask, self.tick)
            if ask <= bid:
                ask = q(bid + self.tick, self.tick)
            for side, price in (("Buy", bid), ("Sell", ask)):
                # Post-only orders are rejected outright when they cross. An
                # older manual close or a wide quote can sit inside the desired
                # ladder, so shift the level by one tick and keep the book
                # two-sided instead of logging a rejection every requote.
                if side == "Buy" and best_ask > 0 and price >= best_ask:
                    shifted = q(best_ask - self.tick, self.tick)
                    LOG.info(
                        "bid %s would cross the resting ask %s; quoting %s",
                        fmt(price),
                        fmt(best_ask),
                        fmt(shifted),
                    )
                    price = shifted
                elif side == "Sell" and best_bid > 0 and price <= best_bid:
                    shifted = q(best_bid + self.tick, self.tick)
                    LOG.info(
                        "ask %s would cross the resting bid %s; quoting %s",
                        fmt(price),
                        fmt(best_bid),
                        fmt(shifted),
                    )
                    price = shifted
                if price <= 0:
                    continue
                if low > 0 and price < low:
                    LOG.debug("skip %s %s below low limit %s", side, fmt(price), fmt(low))
                    continue
                if high > 0 and price > high:
                    LOG.debug("skip %s %s above high limit %s", side, fmt(price), fmt(high))
                    continue
                volume = max(1, int(self.args.size))
                try:
                    quote = self.bff.quote(
                        self.args.maker_user, side, price, volume, False, self.leverage
                    )
                except BffError as error:
                    LOG.warning("margin quote %s %s x%s failed: %s", side, fmt(price), volume, error)
                    continue
                required = Decimal(str(quote.get("required_hold", "0")))
                available = self.bff.options_free(self.args.maker_user)
                if required > available:
                    LOG.warning(
                        "skip %s x%s @ %s: hold %s > maker available %s",
                        side,
                        volume,
                        fmt(price),
                        fmt(required),
                        fmt(available),
                    )
                    continue
                max_contracts = int(Decimal(str(quote.get("max_contracts", "0") or "0")))
                if max_contracts > 0:
                    volume = min(volume, max_contracts)
                if volume < int(Decimal(str(self.contract.get("minOrder", "1")))):
                    continue
                # The ledger recomputes the hold from the current checkpoint at
                # apply. Pinning the quote epoch makes a market-maker re-quote
                # race the 2s pricer and fail with stale_risk, so let the
                # ledger use its current epoch; the fresh-checkpoint age guard
                # still rejects a genuinely stale mark.
                epoch = 0
                order = self.place(
                    self.args.maker_user,
                    side,
                    price,
                    volume,
                    tif="GTC",
                    post_only=True,
                    reduce_only=False,
                    expected_risk_epoch=epoch,
                    kind="maker",
                )
                if order is None:
                    continue
                sequence = order.get("engine_sequence")
                self.ladder.append(
                    Quote(
                        side=side,
                        price=price,
                        volume=volume,
                        order_id=str(order.get("id", "")),
                        state=str(order.get("state", "")),
                        filled=Decimal(str(order.get("filled_volume", "0") or "0")),
                        engine_sequence=int(sequence) if sequence is not None else None,
                    )
                )
        bids = [quote for quote in self.ladder if quote.side == "Buy"]
        asks = [quote for quote in self.ladder if quote.side == "Sell"]
        LOG.info(
            "ladder: %s bid(s) / %s ask(s) around %s (mark %s, drift %s)",
            len(bids),
            len(asks),
            fmt(q(center, self.tick)),
            fmt(mark_price),
            fmt(self.center_offset),
        )
        return self.ladder

    # ---- taker ---------------------------------------------------------
    def live_bbo(self) -> tuple[Optional[Decimal], Optional[Decimal]]:
        try:
            book = self.bff.book()
        except BffError as error:
            LOG.debug("book read failed: %s", error)
            return None, None

        def prices(rows: List[dict], pick) -> Optional[Decimal]:
            values = []
            for row in rows or []:
                price = Decimal(str((row.get("order") or {}).get("price", "0")))
                if price > 0:
                    values.append(price)
            return pick(values) if values else None

        return prices(book.get("bids") or [], max), prices(book.get("asks") or [], min)

    def taker_trade(self) -> None:
        position = self.bff.position_size(self.args.taker_user, self.contract_id)
        if position < 0:
            LOG.warning("taker has an unexpected short %s; covering", fmt(position))
            _, best_ask = self.live_bbo()
            if best_ask is None:
                LOG.warning("no ask to cover taker short %s", fmt(position))
                return
            self.place(
                self.args.taker_user,
                "Buy",
                best_ask,
                max(1, min(int(abs(position)), int(self.args.size))),
                tif="IOC",
                post_only=False,
                reduce_only=True,
                expected_risk_epoch=0,
                kind="taker-cover",
            )
            return

        max_position = max(int(self.args.max_position), int(self.args.size))
        if position <= 0:
            self.taker_adding = True
        if self.taker_adding and position >= max_position:
            self.taker_adding = False

        if self.taker_adding:
            volume = max(1, min(int(self.args.size), max_position - int(position)))
            _, best_ask = self.live_bbo()
            if best_ask is None:
                local = self.best("Sell")
                best_ask = local.price if local is not None else None
            if best_ask is None:
                LOG.warning("no ask to buy from")
                return
            premium = best_ask * self.multiplier * Decimal(volume)
            if self.bff.options_free(self.args.taker_user) < premium:
                self.ensure_funded(self.args.taker_user, premium + Decimal("100"))
            if self.bff.options_free(self.args.taker_user) < premium:
                LOG.warning(
                    "taker available %s < premium %s; not buying",
                    fmt(self.bff.options_free(self.args.taker_user)),
                    fmt(premium),
                )
                return
            self.place(
                self.args.taker_user,
                "Buy",
                best_ask,
                volume,
                tif="IOC",
                post_only=False,
                reduce_only=False,
                expected_risk_epoch=0,
                kind="taker-buy",
            )
            return

        # Reducing inventory: sell reduce-only into the best live bid so the
        # tape prints a sell after the buy cycle.
        volume = max(1, min(int(self.args.size), max(1, int(position))))
        best_bid, _ = self.live_bbo()
        if best_bid is None:
            local = self.best("Buy")
            best_bid = local.price if local is not None else None
        if best_bid is None:
            LOG.warning("no bid to sell into")
            return
        self.place(
            self.args.taker_user,
            "Sell",
            best_bid,
            volume,
            tif="IOC",
            post_only=False,
            reduce_only=True,
            expected_risk_epoch=0,
            kind="taker-sell",
        )

    # ---- run -----------------------------------------------------------
    def refresh_mark(self) -> Optional[dict]:
        try:
            mark = self.bff.mark()
        except BffError as error:
            LOG.warning("mark read failed: %s", error)
            return None
        if not mark.get("healthy", False):
            LOG.warning("mark is not healthy; waiting")
            return None
        return mark

    def cycle(self) -> None:
        if not self.ensure_funded(self.args.maker_user, self.args.maker_min_collateral):
            LOG.warning("maker collateral is low; quoting what is available")
        mark = self.refresh_mark()
        if mark is None:
            return
        self.place_ladder(mark)
        if self.args.maker_only:
            return
        time.sleep(0.4)
        self.taker_trade()
        time.sleep(0.5)
        mark = self.refresh_mark()
        if mark is not None:
            self.place_ladder(mark)

    def cleanup(self) -> None:
        LOG.info(
            "stopping: cancelling maker orders%s",
            "" if self.args.maker_only else " and flattening taker",
        )
        if not self.args.maker_only:
            for _ in range(8):
                try:
                    position = self.bff.position_size(self.args.taker_user, self.contract_id)
                except BffError as error:
                    LOG.warning("position read failed during cleanup: %s", error)
                    break
                if position == 0:
                    break
                best_bid, best_ask = self.live_bbo()
                if position > 0:
                    if best_bid is None:
                        local = self.best("Buy")
                        best_bid = local.price if local is not None else None
                    if best_bid is None:
                        LOG.warning("no bid to flatten taker long %s", fmt(position))
                        break
                    side = "Sell"
                    price = best_bid
                else:
                    if best_ask is None:
                        local = self.best("Sell")
                        best_ask = local.price if local is not None else None
                    if best_ask is None:
                        LOG.warning("no ask to flatten taker short %s", fmt(position))
                        break
                    side = "Buy"
                    price = best_ask
                volume = max(1, min(int(abs(position)), int(self.args.size)))
                try:
                    filled = self.place(
                        self.args.taker_user,
                        side,
                        price,
                        volume,
                        tif="IOC",
                        post_only=False,
                        reduce_only=True,
                        expected_risk_epoch=0,
                        kind="cleanup",
                    )
                except BffError as error:
                    LOG.warning("flatten failed: %s", error)
                    break
                if filled is None:
                    break
                time.sleep(0.3)
        self.cancel_maker_orders()
        try:
            maker = self.bff.position_size(self.args.maker_user, self.contract_id)
            taker = self.bff.position_size(self.args.taker_user, self.contract_id)
            LOG.info(
                "final positions: maker %s, taker %s; open orders %s",
                fmt(maker),
                fmt(taker),
                len(
                    [
                        row
                        for row in self.bff.orders(self.args.maker_user, True, 128)
                        if int((row.get("order") or row).get("contract", 0))
                        == self.contract_id
                    ]
                ),
            )
        except BffError:
            pass

    def run(self) -> int:
        self.load_contract()
        mark = self.refresh_mark()
        if mark is None:
            LOG.error("no healthy mark for %s", self.args.target)
            return 1
        mark_price = Decimal(str(mark.get("markPrice", "0")))
        LOG.info(
            "user %s options free %s; user %s options free %s; mark %s",
            self.args.maker_user,
            fmt(self.bff.options_free(self.args.maker_user)),
            self.args.taker_user,
            fmt(self.bff.options_free(self.args.taker_user)),
            fmt(mark_price),
        )
        plan = []
        for level in range(max(1, self.args.levels)):
            plan.append(
                (
                    q(mark_price - self.args.spread - self.args.step * level, self.tick),
                    q(mark_price + self.args.spread + self.args.step * level, self.tick),
                )
            )
        if self.args.dry_run:
            for level, (bid, ask) in enumerate(plan):
                LOG.info(
                    "level %s: bid %s x%s, ask %s x%s",
                    level,
                    fmt(bid),
                    self.args.size,
                    fmt(ask),
                    self.args.size,
                )
            LOG.info("dry-run: no orders placed")
            return 0
        if not self.args.maker_only and not self.ensure_funded(
            self.args.taker_user, self.args.min_collateral
        ):
            LOG.warning("taker collateral is low; buying will top up when possible")
        if self.args.once:
            try:
                self.cycle()
            except BffError as error:
                LOG.error("cycle failed: %s", error)
                return 1
            finally:
                self.cleanup()
            return 0
        signal.signal(signal.SIGINT, self._stop)
        signal.signal(signal.SIGTERM, self._stop)
        started = time.monotonic()
        next_trade = started + self.args.trade_every
        next_requote = started + self.args.requote
        try:
            self.cycle()
            while not self.stop:
                now = time.monotonic()
                if self.args.duration and now - started >= self.args.duration:
                    break
                if now >= next_requote:
                    if self.ensure_funded(
                        self.args.maker_user, self.args.maker_min_collateral
                    ):
                        mark = self.refresh_mark()
                        if mark is not None:
                            self.place_ladder(mark)
                    next_requote = now + self.args.requote
                if now >= next_trade and not self.args.maker_only:
                    for _ in range(max(1, self.args.burst)):
                        self.taker_trade()
                        if self.stop:
                            break
                        time.sleep(0.25)
                    mark = self.refresh_mark()
                    if mark is not None:
                        self.place_ladder(mark)
                    next_trade = time.monotonic() + self.args.trade_every
                time.sleep(self.args.interval)
        finally:
            self.cleanup()
        return 0

    def _stop(self, _signum, _frame) -> None:
        self.stop = True


def parse_args(argv: List[str]) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bff", default="http://orders.match-eu-1.example")
    parser.add_argument(
        "--target",
        default="qqq-630c",
        help="BFF options target id, contract symbol (QQQ-261225-630-C), or alias (qqq-500c)",
    )
    parser.add_argument("--spot-target", default="gbpusd")
    parser.add_argument("--asset", default="USD", help="spot collateral asset code")
    parser.add_argument("--maker-user", type=int, default=1)
    parser.add_argument("--taker-user", type=int, default=2)
    parser.add_argument(
        "--maker-only",
        action="store_true",
        help="quote the ladder without taker trades (liquidity for a manual close)",
    )
    parser.add_argument("--levels", type=int, default=2)
    parser.add_argument("--size", type=int, default=1, help="contracts per level and per taker order")
    parser.add_argument("--spread", default="0.20", help="distance from mark, per share")
    parser.add_argument("--step", default="0.10", help="distance between levels, per share")
    parser.add_argument("--jitter", default="0.02", help="random +/- price offset per level")
    parser.add_argument("--drift", default="0.05", help="max random-walk offset from the mark")
    parser.add_argument("--leverage", type=int, default=5)
    parser.add_argument("--trade-every", type=float, default=2.0)
    parser.add_argument("--requote", type=float, default=3.0)
    parser.add_argument("--burst", type=int, default=2, help="taker orders per trade event")
    parser.add_argument(
        "--max-position", type=int, default=3, help="taker inventory cap before selling down"
    )
    parser.add_argument("--seed", type=int, default=None, help="random seed for jitter/drift")
    parser.add_argument("--duration", type=float, default=0.0)
    parser.add_argument("--interval", type=float, default=0.5)
    parser.add_argument("--fund", default="10000", help="spot -> options top-up in USD")
    parser.add_argument("--min-collateral", default="5000")
    parser.add_argument("--maker-min-collateral", default="30000")
    parser.add_argument("--fund-wait", type=float, default=20.0)
    parser.add_argument("--order-wait", type=float, default=8.0)
    parser.add_argument("--timeout", type=float, default=10.0)
    parser.add_argument("--once", action="store_true", help="one quote/trade cycle, then exit")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--verbose", action="store_true")
    args = parser.parse_args(argv)
    args.spread = Decimal(args.spread)
    args.step = Decimal(args.step)
    args.jitter = Decimal(args.jitter)
    args.drift = Decimal(args.drift)
    args.fund = Decimal(args.fund)
    args.min_collateral = Decimal(args.min_collateral)
    args.maker_min_collateral = Decimal(args.maker_min_collateral)
    if args.size < 1:
        parser.error("--size must be at least 1")
    if args.spread < 0 or args.step < 0:
        parser.error("--spread and --step must be non-negative")
    if args.jitter < 0 or args.drift < 0:
        parser.error("--jitter and --drift must be non-negative")
    if args.burst < 1:
        parser.error("--burst must be at least 1")
    if args.max_position < 1:
        parser.error("--max-position must be at least 1")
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
        return simulator.run()
    except BffError as error:
        LOG.error("%s", error)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
