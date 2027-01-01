"""Refresh the bundled, timestamped public market data. Requires Python 3 and curl."""
import concurrent.futures
import csv
import datetime as dt
import io
import json
import pathlib
import subprocess
import zipfile
from urllib.parse import urlencode

ROOT = pathlib.Path(__file__).resolve().parents[1]
API = "https://data-api.binance.vision/api/v3/"
BASES = "BTC ETH BNB SOL XRP DOGE ADA TRX AVAX LINK LTC BCH SUI DOT TON UNI AAVE NEAR ATOM ARB XLM FIL OP USDC".split()
PAIRS = {base + "USDT": (base, "USDT") for base in BASES}
PAIRS.update({base + quote: (base, quote) for base in ["BTC", "ETH", "SOL", "BNB"] for quote in ["USDC", "BTC"] if base != quote})
FUTURES = ["BTCUSDT", "ETHUSDT", "BNBUSDT", "SOLUSDT", "XRPUSDT", "DOGEUSDT"]

def get(url):
    return subprocess.check_output(["curl", "-gfsSL", "--compressed", "--retry", "2", "--max-time", "35", url])

def query(path):
    return json.loads(get(API + path))

def candle(row):
    return [int(row[0])] + [float(v) for v in row[1:6]]

def capture(symbol):
    series = {}
    for frame, count in [("1h", 169), ("15m", 96), ("1d", 96)]:
        series[frame] = [candle(row) for row in query(f"klines?symbol={symbol}&interval={frame}&limit={count}")]
    book = query(f"depth?symbol={symbol}&limit=10")
    recent = query(f"aggTrades?symbol={symbol}&limit=18")
    return symbol, {"bars": series, "book": {"bids": book["bids"], "asks": book["asks"]},
                    "trades": [[r["T"], r["p"], r["q"], r["m"]] for r in reversed(recent)]}

def write(name, data):
    target = ROOT / "data" / (name + ".json")
    temporary = target.with_suffix(".tmp")
    temporary.write_text(json.dumps(data, ensure_ascii=False, separators=(",", ":")))
    temporary.replace(target)

def group_bars(rows, span):
    bars = {}
    for t, o, h, l, c, v in rows:
        start = t // span * span
        if start in bars:
            bar = bars[start]
            bar[2] = max(bar[2], h)
            bar[3] = min(bar[3], l)
            bar[4] = c
            bar[5] += v
        else:
            bars[start] = [start, o, h, l, c, v]
    return list(bars.values())

def archived_candles(symbol, period, key):
    url = f"https://data.binance.vision/data/futures/um/{period}/markPriceKlines/{symbol}/15m/{symbol}-15m-{key}.zip"
    with zipfile.ZipFile(io.BytesIO(get(url))) as z:
        rows = csv.reader(io.TextIOWrapper(z.open(z.namelist()[0])))
        return [candle(row) for row in rows if row[0].isdigit()]

def capture_futures():
    end = dt.datetime.now(dt.timezone.utc).date() - dt.timedelta(days=1)
    first = end.replace(day=1)
    previous = first - dt.timedelta(days=1)
    keys = [("monthly", previous.strftime("%Y-%m"))] + [
        ("daily", (first + dt.timedelta(days=i)).isoformat()) for i in range(end.day)
    ]
    def capture_contract(symbol):
        candles = []
        for period, key in keys:
            try:
                candles.extend(archived_candles(symbol, period, key))
            except subprocess.CalledProcessError:
                if key != end.isoformat():
                    raise
        return symbol, {frame: group_bars(candles, span)[-170:] for frame, span in [
            ("15m", 900000), ("1h", 3600000), ("4h", 14400000), ("1d", 86400000)]}
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        history = dict(pool.map(capture_contract, FUTURES))
    mark = {s: {"price": data["15m"][-1][4], "at": data["15m"][-1][0]+899999} for s,data in history.items()}
    return mark, history

def main():
    records = {r["symbol"]: r for r in query("ticker/24hr?" + urlencode({"symbols": json.dumps(list(PAIRS), separators=(",", ":"))})) if r["symbol"] in PAIRS and int(r["count"]) > 0}
    quotes = {}
    for symbol, (base, quote) in PAIRS.items():
        if symbol not in records:
            continue
        r = records[symbol]
        quotes[symbol] = {"symbol": symbol, "base": base, "quote": quote,
                          "price": float(r["lastPrice"]), "change": float(r["priceChangePercent"]),
                          "high": float(r["highPrice"]), "low": float(r["lowPrice"]),
                          "volume": float(r["quoteVolume"]), "at": int(r["closeTime"])}
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        details = dict(pool.map(capture, quotes))
    for symbol, detail in details.items():
        quotes[symbol]["spark"] = [r[4] for r in detail["bars"]["1h"][::4]]
    mark, history = capture_futures()
    write("futures-history", history)
    write("market-snapshot", quotes)
    write("market-detail", details)
    write("futures-snapshot", mark)
    print(f"Captured {len(quotes)} spot pairs and {len(mark)} perpetual contracts")

if __name__ == "__main__":
    import sys
    if "--futures-only" in sys.argv:
        mark, history = capture_futures()
        write("futures-history", history)
        write("futures-snapshot", mark)
    else:
        main()
