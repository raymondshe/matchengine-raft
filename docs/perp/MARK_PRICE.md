# Perpetual index and mark price (#46c)

The mark is an **off-ledger risk observation**, not a ledger tick. Normal placements and fills
carry no mark bytes. Only mark-triggered risk decisions (`TriggerPerpConditional`, later
liquidation/ADL) and an optional coarse `SetMarkCheckpoint` write a mark to the perp ledger, and
each carries the `mark_epoch`, `mark` and `position_seq` it used so the ledger can reject stale
decisions.

The implementation is `perp_ledger/src/mark.rs` (aggregation, exchange parsers, deterministic
trigger loop) and `perp_ledger/src/bin/perp-mark.rs` (HTTP API, NATS publisher, checkpoint writer
and trigger worker).

## Formula

For each instrument the service aggregates fresh venue observations, then computes the
Binance/OKX/Bybit-style three-reference median:

```text
index  = trimmed median of the venue index prices
mid    = median(bid) + median(ask) / 2
basis  = mid - index
ema    = ema_before + (basis - ema_before) * alpha        # alpha = 0.2
P1     = index + ema                                     # smoothed basis
P2     = index * (1 + funding_rate * time_to_funding / funding_interval)
P3     = median(median(bid), median(ask), median(last))
mark   = median(P1, P2, P3)
```

`time_to_funding` is `min(next_funding - now, funding_interval) / funding_interval`.

The mark is deliberately **not clamped** to the order price band. Clamping could hide a real
index move and understate liquidation risk. The deviation guard makes the view unhealthy instead,
and consumers halt new risk.

## Source policy

- A quote is fresh when `index`, `bid` and `ask` are positive, `ask >= bid`, and its timestamp is
  within `InstrumentSpec.max_mark_age_ms`.
- The raw index is the median of fresh sources; a source more than
  `max_mark_deviation_bps` from that median is dropped.
- Fewer than `--min-sources` accepted sources makes the view unhealthy (`source quorum`).
- A mark/index divergence over `max_mark_deviation_bps` makes the view unhealthy. The published
  `mark` is still the computed value (audit), but `healthy=false` with a reason.
- Bid/ask/last/funding are the medians across accepted sources, so one venue cannot move any leg.
- Live mode refreshes each configured venue in its own background task into a latest-value cache;
  the publication tick only snapshots that cache, so a slow DNS lookup or HTTP timeout on one venue
  cannot stretch the mark cadence. Quotes are timestamped when the fetch completes (not when it
  starts), a failed venue keeps its last-good quote only until `max_mark_age_ms` filters it out,
  and repeated source failures are logged through the shared 30-second `FailureLog` with retry
  backoff. `--probe` remains a one-shot concurrent fetch and prints the available quotes.

## Exchange adapters

| Venue | Endpoints | Fields |
|---|---|---|
| Binance USD-M | `/fapi/v1/premiumIndex`, `/fapi/v1/ticker/bookTicker`, `/fapi/v1/ticker/price` | `indexPrice`, `bidPrice`/`askPrice`, `price`, `lastFundingRate`, `nextFundingTime` |
| OKX | `/api/v5/public/mark-price`, `/api/v5/market/index-tickers`, `/api/v5/market/ticker`, `/api/v5/public/funding-rate` | `idxPx`, `bidPx`/`askPx`, `last`, `fundingRate`, `nextFundingTime` |
| Bybit | `/v5/market/tickers?category=linear` | `indexPrice`, `bid1Price`/`ask1Price`, `lastPrice`, `fundingRate`, `nextFundingTime` |
| Gate.io USD-M | `/api/v4/futures/usdt/tickers`, `/api/v4/futures/usdt/contracts/{contract}` | `index_price`, `highest_bid`/`lowest_ask`, `last`, `funding_rate`, `funding_next_apply` |

OKX splits the swap instrument (`BTC-USDT-SWAP`, used for mark/ticker/funding) from the index
instrument (`BTC-USDT`, used for `index-tickers`); both are flags on the binary. Payload decimals
are parsed as `Fixed` (18-scale) from the source text. Binance JSON numbers are converted through
their source text, never `f64`, so 18-digit funding values stay exact.

Select venues with `--venues binance,okx,bybit,gate` (default `binance,okx,bybit`).
`--proxy <http-url>` routes Binance/OKX/Bybit through an HTTP proxy; Gate.io always uses a direct
client so it remains a fallback when the proxy is unavailable. This is useful in a lab where only
the host browser has proxy access: the OrbStack manifest uses `--venues binance,gate` and
`--proxy http://host.docker.internal:11003`.

## Worked example (deterministic)

All amounts are exact 18-scale decimals. Three venues at index 60000, bid 59990, ask 60010, last
60001, funding 0.0001, next funding 4 h away on an 8 h interval, alpha 0.2:

```text
mid = 60000, basis = 0, ema = 0
P1 = 60000
P2 = 60000 * (1 + 0.0001 * 0.5) = 60003
P3 = median(59990, 60010, 60001) = 60001
mark = median(60000, 60003, 60001) = 60001
```

The next observation moves mid to 60010 (+10 basis). The EMA becomes `0 + 10 * 0.2 = 2`:

```text
P1 = 60002
P2 = 60003
P3 = 60001
mark = median(60002, 60003, 60001) = 60002
```

`mark::tests::documented_worked_example_matches_to_the_last_decimal` asserts these exact values,
and `mark::tests::binance_okx_bybit_fixtures_parse_to_a_mark` asserts the three exchange payload
shapes (including Binance's numeric `nextFundingTime`).

## Live probe

`perp-mark --probe --live` fetches one sample, prints the normalized quotes and the computed mark,
and exits without contacting the ledger. A 2026-12-06 sample from the development host (values
trimmed for width):

```json
{
  "venue": "binance", "index": "44942.43804348", "bid": "44924.4", "ask": "44924.5",
  "last": "44917", "fundingRate": "-0.00001067", "nextFundingMs": 1796572800000
}
{
  "venue": "okx", "index": "44956.7", "bid": "44929.4", "ask": "44929.5",
  "last": "44929.5", "fundingRate": "-0.0000861826238888", "nextFundingMs": 1796601600000
}
{
  "venue": "bybit", "index": "44956.19", "bid": "44926.3", "ask": "44926.4",
  "last": "44926.4", "fundingRate": "-0.00005461", "nextFundingMs": 1796572800000
}
```

The published view was `healthy=true` with sources `["binance", "okx", "bybit"]`, index
`44949.43668116`, and mark `44926.4` (P3 dominated; the negative funding leg pulled P2 above the
index). External oracle coverage beyond this probe is **lab-limited**: the single-host lab has one
network vantage point, no cross-region latency or venue-outage evidence, and no licensed index
feed. Production should add a second aggregation site and licensed/qualified index sources.

## Consumers

### BFF pre-trade gate

A perpetual `OrderSystem` target may set `perpMarkAddr`. When set, `order_system/src/perp_flow.rs`
reads `GET /v1/mark/{instrument}` **before** the ledger reservation and the engine write:

| Condition | HTTP | `kind` |
|---|---|---|
| service unreachable / no mark yet / 5xx | 503 | `perp_mark_unavailable` |
| `healthy=false` | 503 | `perp_mark_unhealthy` |
| older than `maxMarkAgeMs` | 503 | `perp_mark_stale` |
| limit price outside `priceBandBps` of mark | 400 | `perp_price_band` |

Reduce-only orders and cancels skip the gate so de-risking remains possible during a halt. Market
orders carry no limit price and are not banded at entry. A rejected order consumes no ledger
sequence, creates no hold/intent and writes no engine entry.

The target is also rejected earlier when `perpTarget` does not match the replicated
`InstrumentSpec.target` (`perp_target_mismatch`) or the instrument is missing
(`perp_instrument_missing`).

### Public market-data stream

`perp-mark` is the publisher. It offers the observation on two transports:

- **NATS (primary):** `--nats-url` plus `--nats-subject-prefix <prefix>` publishes the latest
  `MarkView` JSON to `<prefix>.mark.<instrument>` on every tick (healthy and unhealthy). Core
  NATS is at-most-once; the publisher reconnects and republishes the current observation, and a
  slow consumer never queues a backlog because only the latest value matters.
- **HTTP (synchronous fallback):** `GET /v1/mark/<instrument>` stays the contract for the BFF
  risk gate, funding and liquidation workers, and for the market-data service when the subject is
  stale or NATS is unavailable.

### Binance contract (confirmed 2026-12-07)

USDⓈ-M pushes mark and index together on `<symbol>@markPrice` and `<symbol>@markPrice@1s`
(`e=markPriceUpdate`, `p` mark, `i` index, `P` estimated settle, `r` funding, `T` next funding);
there is no separate USDⓈ-M `indexPrice` WebSocket stream (COIN-M has `<pair>@indexPrice`). History
is REST: `GET /fapi/v1/premiumIndex?symbol=`, `GET /fapi/v1/markPriceKlines?symbol=` and
`GET /fapi/v1/indexPriceKlines?pair=`. A live USDⓈ-M response returns 12-field rows with `"0"`
volumes and the observation count in field 8, which is why our klines put the tick count there. The
terminal therefore reads `markPrice.i`; it never opens a separate index stream or calls the private
mark API.

`market_data_system --mark-nats <symbol>:<instrument>:<subject>` (repeatable, with the NATS URL
defaulting to `--nats-url` or `--mark-nats-url`) subscribes to that subject and serves the
Binance `markPriceUpdate` shape on `<symbol>@markPrice` and `<symbol>@markPrice@1s`: `p` (mark),
`i` (index), `P` (estimated settle; V1 uses the index as the settlement reference because it has no
settlement-window average), `r` (funding), `T` (next funding), plus additive
`epoch`, `healthy`, `reason`, `sources`, `openInterest`, `insuranceBalance` and `fundingEpoch`.
`--mark-url <symbol>:<instrument>:<base-url>` remains the HTTP fallback and poll cadence. When
the subject is quiet for three poll intervals the service polls HTTP; with no HTTP URL it
republishes the last observation as `healthy=false` instead of freezing a stale value. The
latest view is cached for a subscribe-time snapshot. The terminal's contract strip and dashed
chart line read this public stream; they never call the private mark API. A live OrbStack sample
(2026-12-07) carried `p=60000`, `i=60000`, `r=0.0001`, `openInterest=0.22`,
`insuranceBalance=0` and `fundingEpoch=175` with three healthy sources.

The same observation is projected over REST, matching Binance's premium-index and price-kline
endpoints:

| Endpoint | Shape |
|---|---|
| `GET /fapi/v1/premiumIndex?symbol=<symbol>` | `symbol`, `markPrice`, `indexPrice`, `estimatedSettlePrice`, `lastFundingRate`, `nextFundingTime`, `interestRate`, `time`, plus additive risk/health fields |
| `GET /fapi/v1/markPriceKlines?symbol=&interval=&startTime=&endTime=&limit=` | Binance kline arrays from the mark ticks |
| `GET /fapi/v1/indexPriceKlines?pair=&interval=&startTime=&endTime=&limit=` | Binance kline arrays from the index ticks (`pair` is Binance's parameter; the service also accepts the public `symbol`) |

With `--history`, the history writer records one healthy observation per second in the TDengine
`price_ticks` super table (`ts`, `mark`, `idx`, tag `symbol`) and aggregates windows at read time
with `INTERVAL`/`FIRST`/`MAX`/`MIN`/`LAST`. The price tables are additive: a deployment without
mark history keeps serving trade bars, and a missing table only disables these REST endpoints.
Rows are sparse (a window with no observation is omitted) because a gap means the collector was
down, not that the price was flat. Binance has no separate USDⓈ-M `indexPrice` WebSocket stream;
`i` inside `markPrice` is the index, which is why the terminal reads `markPrice.i`.

### Trigger worker

`perp-mark --trigger` runs one pass per mark tick:

1. `GetTriggerable(instrument, mark, limit)` reads the replicated conditional index.
2. For each pending mark-sourced conditional it reads `GetPosition` and submits
   `TriggerPerpConditional` with the deterministic `decision_id`, exact `mark_epoch`, `mark` and
   `position_seq`.
3. The ledger rejects a stale epoch/position sequence; the next pass re-reads. A repeated pass
   with the same mark epoch is idempotent.
4. A triggered conditional creates the normal perp intent/outbox record; the dispatcher remains
   the sole engine writer and the ingestor confirms the fill.

`decision_id` is the first 8 bytes of a BLAKE3 hash over `(instrument, order_id, trigger_kind,
mark_epoch)` widened to the JSON-safe `u128` range.

### Checkpoints

`--checkpoint-ms N` writes `SetMarkCheckpoint(epoch, [(instrument, MarkPoint)])` at most every N
ms. This is the only continuous mark record the ledger sees; it exists for read/backstop and PnL
display, not for order admission. `0` disables it. A failed checkpoint is retried on a later tick.

A checkpoint also sweeps resting **risk-increasing** limit orders whose price is outside the
instrument's `priceBandBps` around the new mark (for example 500 bps in the quickstart) by queuing
`CancelPerpIntent`; reduce-only orders are never swept. The quickstart writes a checkpoint every
2 s (`--checkpoint-ms 2000`), so a resting order that was inside the band at placement can be
auto-cancelled after a fast mark move. The engine cancel event carries no explicit reason, so the
terminal's notification centre and ticket banner explain a reasonless backend cancel as a possible
mark-band sweep rather than leaving it silent (TERM-206).

## Running it

Lab MVP (mock source at 60000, so the demo orders at 60000 stay in band):

```sh
./scripts/demo-perp-mvp.sh
curl -s http://127.0.0.1:27700/v1/mark/1 | jq
```

Standalone live source:

```sh
perp-mark --ledger-addr 127.0.0.1:7200 --instrument 1 --listen 0.0.0.0:7300 \
  --nats-url nats://127.0.0.1:4222 --nats-subject-prefix md.eu-1.perp \
  --live --venues binance,gate --min-sources 2 --interval-ms 1000 \
  --checkpoint-ms 60000 --risk-ms 5000 --trigger
```

One-shot probe (no ledger):

```sh
perp-mark --probe --live --venues binance,gate \
  --binance-symbol BTCUSDT --okx-inst BTC-USDT-SWAP --bybit-symbol BTCUSDT
```

Kubernetes: `k8s_control_plane/deploy/perp-btcusdt.yaml` declares the market and
its `mark` settings; the operator renders the `perp-btcusdt-mark-1`
Deployment/Service from the `PerpLedgerService` market. Add
`"perpMarkAddr": "http://perp-btcusdt-mark-1.match-eu-1.svc.cluster.local:7300"` to the shared `OrderSystem`
perp target to enable the BFF gate.

## Acceptance mapping

| #46c requirement | Evidence |
|---|---|
| bad target rejected before Raft | `perp_order_entry_test`: `perp_target_mismatch`, engine order count unchanged |
| bad mark rejected before the ledger/engine | `perp_flow::tests`: unhealthy/stale/unreachable → 503, no reservation |
| bad price band rejected before the ledger/engine | `perp_flow::tests`: 600 bps price at a 500 bps band → 400 `perp_price_band` |
| multi-source index + three-reference mark | `mark::tests` (outlier filter, quorum, staleness, funding-time leg, exact worked example) |
| 1–3 s cadence, per-instrument loops, sharded workers | `perp-mark --interval-ms` (default 1000); one worker process per instrument, deployable per shard |
| optional coarse checkpoint | `--checkpoint-ms` + `SetMarkCheckpoint` |
| live trigger worker | `perp-mark --trigger` → `trigger_once`; pipeline test triggers a TP conditional |
| normal trading writes zero mark bytes | BFF e2e asserts the ledger mark is `None` after a placement; intents/fills have no mark field |
| published Binance/OKX/Bybit examples reproduce | parser fixtures + `docs/perp/MARK_PRICE.md` worked example + live `--probe` sample |
