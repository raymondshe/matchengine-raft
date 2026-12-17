#!/usr/bin/env python3
"""Real-data QQQ feed for the options pricer.

Serves the two inputs `options-pricer` expects:

* ``GET /underlying`` -> ``{"price": "...", "tsMs": 0}`` from Yahoo's QQQ
  chart endpoint (Nasdaq's last trade is the fallback).
* ``GET /quotes`` -> ``[{contract, bid, ask, last, volume, openInterest, tsMs}]``
  from Nasdaq's public QQQ option chain, mapped onto the synthetic contracts
  used by the live cell.

Prices are **per share**, matching the engine/ledger price convention. The
pricer applies the contract multiplier only to notional, stress margin and
per-contract Greeks.

The Nasdaq chain is delayed public data. Run this as a lab feed only.

Local example:

    python3 scripts/options-qqq-feed.py \
      --contracts /tmp/risk-contracts.json \
      --listen 0.0.0.0:24910

Kubernetes example: see ``k8s_control_plane/deploy/options-qqq-pricer.yaml``.
"""

from __future__ import annotations

import argparse
import datetime
import json
import logging
import re
import threading
import time
import urllib.error
import urllib.request
from decimal import Decimal
from decimal import InvalidOperation
from http.server import BaseHTTPRequestHandler
from http.server import ThreadingHTTPServer

LOG = logging.getLogger("options-qqq-feed")

NASDAQ_URL = (
    "https://api.nasdaq.com/api/quote/{symbol}/option-chain"
    "?assetclass=etf&limit=10000"
)
NASDAQ_INFO_URL = (
    "https://api.nasdaq.com/api/quote/{symbol}/info?assetclass=etf"
)
YAHOO_URL = (
    "https://query1.finance.yahoo.com/v8/finance/chart/"
    "{symbol}?interval=1m&range=1d"
)
HEADERS = {
    "User-Agent": (
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) "
        "AppleWebKit/537.36 (KHTML, like Gecko) Chrome/126 Safari/537.36"
    ),
    "Accept": "application/json,text/plain,*/*",
}

MONTHS = {
    "jan": 1,
    "january": 1,
    "feb": 2,
    "february": 2,
    "mar": 3,
    "march": 3,
    "apr": 4,
    "april": 4,
    "may": 5,
    "jun": 6,
    "june": 6,
    "jul": 7,
    "july": 7,
    "aug": 8,
    "august": 8,
    "sep": 9,
    "sept": 9,
    "september": 9,
    "oct": 10,
    "october": 10,
    "nov": 11,
    "november": 11,
    "dec": 12,
    "december": 12,
}


def fmt(value: Decimal) -> str:
    """Format a Decimal without scientific notation."""
    return format(value, "f")


def decimal_field(value) -> Decimal:
    """Parse a Nasdaq field such as ``1,234.50``, ``--`` or ``$653.81``."""
    if value is None:
        return Decimal(0)
    text = str(value).strip().replace(",", "").replace("$", "")
    if not text or text in {"--", "-", "N/A", "n/a"}:
        return Decimal(0)
    try:
        return Decimal(text)
    except InvalidOperation:
        return Decimal(0)


def fetch_json(url: str, timeout: float) -> dict:
    request = urllib.request.Request(url, headers=HEADERS)
    with urllib.request.urlopen(request, timeout=timeout) as response:
        return json.loads(response.read().decode("utf-8"))


def days_from_civil(year: int, month: int, day: int) -> int:
    """Days since 1970-01-01 (Howard Hinnant's algorithm)."""
    year -= month <= 2
    era = (year if year >= 0 else year - 399) // 400
    yoe = year - era * 400
    doy = (153 * (month + (-3 if month > 2 else 9)) + 2) // 5 + day - 1
    doe = yoe * 365 + yoe // 4 - yoe // 100 + doy
    return era * 146097 + doe - 719468


def civil_from_days(days: int) -> tuple[int, int, int]:
    """Inverse of :func:`days_from_civil`."""
    z = days + 719468
    era = (z if z >= 0 else z - 146096) // 146097
    doe = z - era * 146097
    yoe = (doe - doe // 1460 + doe // 36524 - doe // 146096) // 365
    year = yoe + era * 400
    doy = doe - (365 * yoe + yoe // 4 - yoe // 100)
    mp = (5 * doy + 2) // 153
    day = doy - (153 * mp + 2) // 5 + 1
    month = mp + (3 if mp < 10 else -9)
    return year + (month <= 2), month, day


def parse_group_date(text: str, default_year: int) -> int | None:
    """Parse ``December 24, 2026`` (or ``Dec 24``) into a day number."""
    match = re.search(r"([A-Za-z]+)\s+(\d{1,2})(?:,\s*(\d{4}))?", text or "")
    if not match:
        return None
    month = MONTHS.get(match.group(1).lower())
    if month is None:
        return None
    day = int(match.group(2))
    year = int(match.group(3)) if match.group(3) else default_year
    return days_from_civil(year, month, day)


def load_contracts(path: str) -> list[dict]:
    with open(path, "r", encoding="utf-8") as handle:
        rows = json.load(handle)
    contracts = []
    for row in rows:
        contracts.append(
            {
                "contract": int(row["contract"]),
                "strike": Decimal(str(row["strike"]).replace(",", "")),
                "right": str(row["right"]).lower(),
                "multiplier": Decimal(str(row["multiplier"])),
                "expiry_ts": int(
                    row.get("expiryTs", row.get("expiry_ts", 0))
                ),
            }
        )
    return contracts


def select_expiry(rows: list[dict], target_day: int) -> tuple[str, int] | None:
    """Pick the Nasdaq expiry group closest to the contract expiry."""
    groups: dict[str, int] = {}
    current = None
    for row in rows:
        group = (row.get("expirygroup") or "").strip()
        if group:
            current = group
            parsed = parse_group_date(group, 1970)
            if parsed is not None:
                groups[group] = parsed
        elif current is None:
            # Some responses put the short label on the data rows.
            label = (row.get("expiryDate") or "").strip()
            if label:
                parsed = parse_group_date(label, 1970)
                if parsed is not None:
                    groups.setdefault(label, parsed)
                    current = label
    if not groups:
        return None
    best = min(groups.items(), key=lambda item: abs(item[1] - target_day))
    return best[0], best[1]


def quote_rows(
    rows: list[dict], contracts: list[dict], target_day: int
) -> list[dict]:
    selected = select_expiry(rows, target_day)
    if selected is None:
        raise RuntimeError("Nasdaq response has no expiry groups")
    group_name, group_day = selected
    group_rows = []
    current = None
    for row in rows:
        header = (row.get("expirygroup") or "").strip()
        if header:
            current = header
            continue
        label = (row.get("expiryDate") or "").strip()
        if label and current is None:
            current = label
        if current != group_name:
            continue
        strike = decimal_field(row.get("strike"))
        if strike <= 0:
            continue
        group_rows.append((strike, row))

    by_key: dict[tuple[Decimal, str], dict] = {}
    for strike, row in group_rows:
        by_key[(strike, "call")] = row
        by_key[(strike, "put")] = row

    quotes = []
    for contract in contracts:
        row = by_key.get((contract["strike"], contract["right"]))
        if row is None:
            continue
        prefix = "c" if contract["right"] == "call" else "p"
        bid = decimal_field(row.get(f"{prefix}_Bid"))
        ask = decimal_field(row.get(f"{prefix}_Ask"))
        last = decimal_field(row.get(f"{prefix}_Last"))
        if bid <= 0 and ask <= 0 and last <= 0:
            continue
        quotes.append(
            {
                "contract": contract["contract"],
                "bid": fmt(bid),
                "ask": fmt(ask),
                "last": fmt(last),
                "volume": fmt(decimal_field(row.get(f"{prefix}_Volume"))),
                "openInterest": fmt(
                    decimal_field(row.get(f"{prefix}_Openinterest"))
                ),
                "tsMs": 0,
            }
        )
    LOG.info(
        "mapped %d/%d contracts to Nasdaq expiry %s (%d rows)",
        len(quotes),
        len(contracts),
        group_name,
        len(group_rows),
    )
    return quotes


def fetch_underlying(symbol: str, timeout: float) -> Decimal:
    url = YAHOO_URL.format(symbol=symbol)
    try:
        payload = fetch_json(url, timeout)
        result = (payload.get("chart") or {}).get("result") or []
        if result:
            price = (result[0].get("meta") or {}).get("regularMarketPrice")
            if price is not None and float(price) > 0:
                return Decimal(str(price))
    except Exception as error:  # noqa: BLE001 - fall through to Nasdaq
        LOG.warning("Yahoo underlying fetch failed: %s", error)
    url = NASDAQ_INFO_URL.format(symbol=symbol)
    payload = fetch_json(url, timeout)
    data = payload.get("data") or {}
    primary = data.get("primaryData") or {}
    for candidate in (primary.get("lastSalePrice"), data.get("lastTrade")):
        text = str(candidate or "")
        match = re.search(r"\$?([0-9][0-9,]*(?:\.[0-9]+)?)", text)
        if match and decimal_field(match.group(1)) > 0:
            return decimal_field(match.group(1))
    raise RuntimeError("no underlying price from Yahoo or Nasdaq")


class Feed:
    def __init__(self, args: argparse.Namespace) -> None:
        self.args = args
        self.lock = threading.Lock()
        self.quotes: list[dict] = []
        self.quotes_ts = 0.0
        self.underlying = ""
        self.underlying_ts = 0.0
        self.options_error: str | None = None
        self.underlying_error: str | None = None
        self.contracts = load_contracts(args.contracts)
        expiry_ms = int(self.contracts[0].get("expiry_ts", 0))
        if expiry_ms <= 0:
            expiry_ms = int(time.time() * 1000)
        target_day = expiry_ms // 86_400_000
        self.target_day = target_day
        year, month, day = civil_from_days(target_day)
        LOG.info(
            "target expiry %04d-%02d-%02d; %d contracts",
            year,
            month,
            day,
            len(self.contracts),
        )

    def refresh_options(self) -> None:
        try:
            payload = fetch_json(
                NASDAQ_URL.format(symbol=self.args.underlying_symbol),
                self.args.timeout,
            )
            rows = ((payload.get("data") or {}).get("table") or {}).get("rows") or []
            quotes = quote_rows(rows, self.contracts, self.target_day)
            if not quotes:
                raise RuntimeError("no option quotes matched the contracts")
            now_ms = int(time.time() * 1000)
            for quote in quotes:
                quote["tsMs"] = now_ms
            with self.lock:
                self.quotes = quotes
                self.quotes_ts = time.time()
                self.options_error = None
        except Exception as error:  # noqa: BLE001 - keep the last cache
            LOG.warning("option refresh failed: %s", error)
            with self.lock:
                self.options_error = str(error)

    def refresh_underlying(self) -> None:
        try:
            price = fetch_underlying(
                self.args.underlying_symbol, self.args.timeout
            )
            if price <= 0:
                raise RuntimeError("non-positive underlying price")
            with self.lock:
                self.underlying = fmt(price)
                self.underlying_ts = time.time()
                self.underlying_error = None
        except Exception as error:  # noqa: BLE001 - keep the last cache
            LOG.warning("underlying refresh failed: %s", error)
            with self.lock:
                self.underlying_error = str(error)

    def options_loop(self) -> None:
        while True:
            self.refresh_options()
            time.sleep(max(0.5, self.args.refresh_options))

    def underlying_loop(self) -> None:
        while True:
            self.refresh_underlying()
            time.sleep(max(0.5, self.args.refresh_underlying))

    def snapshot(self) -> dict:
        now = time.time()
        with self.lock:
            quotes = list(self.quotes)
            quote_age = (now - self.quotes_ts) * 1000 if self.quotes_ts else None
            underlying = self.underlying
            underlying_age = (
                (now - self.underlying_ts) * 1000
                if self.underlying_ts
                else None
            )
            return {
                "quotes": quotes,
                "quote_age_ms": quote_age,
                "underlying": underlying,
                "underlying_age_ms": underlying_age,
                "underlying_ts_ms": int(self.underlying_ts * 1000) if self.underlying_ts else 0,
                "options_error": self.options_error,
                "underlying_error": self.underlying_error,
            }


class Handler(BaseHTTPRequestHandler):
    server_version = "options-qqq-feed/1"

    def log_message(self, fmt_str, *args):  # noqa: A003 - stdlib signature
        LOG.debug("%s - %s", self.address_string(), fmt_str % args)

    def send_json(self, status: int, body) -> None:
        data = json.dumps(body).encode("utf-8")
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.send_header("Cache-Control", "no-store")
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self) -> None:  # noqa: N802 - stdlib signature
        feed: Feed = self.server.feed  # type: ignore[attr-defined]
        path = self.path.split("?", 1)[0]
        snap = feed.snapshot()
        if path == "/underlying":
            if not snap["underlying"]:
                self.send_json(
                    503,
                    {
                        "error": "no underlying price",
                        "sourceError": snap["underlying_error"],
                    },
                )
                return
            self.send_json(
                200,
                {
                    "price": snap["underlying"],
                    "tsMs": int(snap["underlying_ts_ms"] or 0),
                },
            )
            return
        if path == "/quotes":
            if not snap["quotes"]:
                self.send_json(
                    503,
                    {
                        "error": "no option quotes",
                        "sourceError": snap["options_error"],
                    },
                )
                return
            self.send_json(200, snap["quotes"])
            return
        if path in ("/health", "/ready"):
            stale_ms = feed.args.stale_ms
            quote_stale = (
                snap["quote_age_ms"] is None
                or snap["quote_age_ms"] > stale_ms
            )
            underlying_stale = (
                snap["underlying_age_ms"] is None
                or snap["underlying_age_ms"] > stale_ms
            )
            healthy = (
                bool(snap["quotes"])
                and bool(snap["underlying"])
                and not quote_stale
                and not underlying_stale
            )
            body = {
                "live": True,
                "ready": healthy,
                "healthy": healthy,
                "degraded": not healthy,
                "quotes": len(snap["quotes"]),
                "quote_age_ms": snap["quote_age_ms"],
                "underlying": snap["underlying"],
                "underlying_age_ms": snap["underlying_age_ms"],
                "options_error": snap["options_error"],
                "underlying_error": snap["underlying_error"],
            }
            # Liveness stays 200 while the process is serving; readiness
            # reports whether the cached upstream data is still fresh.
            status = 200 if (path == "/health" or healthy) else 503
            self.send_json(status, body)
            return
        if path == "/metrics":
            self.send_json(
                200,
                {
                    "quotes": len(snap["quotes"]),
                    "quote_age_ms": snap["quote_age_ms"],
                    "underlying_age_ms": snap["underlying_age_ms"],
                    "options_error": snap["options_error"],
                    "underlying_error": snap["underlying_error"],
                },
            )
            return
        self.send_json(404, {"error": "not found"})


def run_once(feed: Feed) -> None:
    feed.refresh_underlying()
    feed.refresh_options()
    snap = feed.snapshot()
    print(
        json.dumps(
            {
                "underlying": snap["underlying"],
                "quotes": snap["quotes"],
                "quote_age_ms": snap["quote_age_ms"],
                "options_error": snap["options_error"],
                "underlying_error": snap["underlying_error"],
            },
            indent=2,
        )
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--contracts", required=True)
    parser.add_argument("--listen", default="0.0.0.0:24910")
    parser.add_argument("--underlying-symbol", default="QQQ")
    parser.add_argument("--refresh-options", type=float, default=10.0)
    parser.add_argument("--refresh-underlying", type=float, default=2.0)
    parser.add_argument("--stale-ms", type=float, default=60_000)
    parser.add_argument("--timeout", type=float, default=12.0)
    parser.add_argument("--once", action="store_true")
    parser.add_argument("--log-level", default="INFO")
    args = parser.parse_args()

    logging.basicConfig(
        level=getattr(logging, args.log_level.upper(), logging.INFO),
        format="%(asctime)s %(levelname)s %(name)s: %(message)s",
    )
    feed = Feed(args)
    if args.once:
        run_once(feed)
        return

    threading.Thread(target=feed.options_loop, daemon=True).start()
    threading.Thread(target=feed.underlying_loop, daemon=True).start()

    host, _, port = args.listen.rpartition(":")
    server = ThreadingHTTPServer((host or "0.0.0.0", int(port)), Handler)
    server.feed = feed  # type: ignore[attr-defined]
    LOG.info("serving options-qqq feed on %s", args.listen)
    server.serve_forever()


if __name__ == "__main__":
    main()
