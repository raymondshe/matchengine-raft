# Perpetual index and mark price (#46c)

The mark is an **off-ledger risk observation**, not a ledger tick. Normal placements and fills
carry no mark bytes. Only mark-triggered risk decisions (`TriggerPerpConditional`, later
liquidation/ADL) and an optional coarse `SetMarkCheckpoint` write a mark to the perp ledger, and
each carries the `mark_epoch`, `mark` and `position_seq` it used so the ledger can reject stale
decisions.

The implementation is `perp_ledger/src/mark.rs` (aggregation, exchange parsers, deterministic
trigger loop) and `perp_ledger/src/bin/perp-mark.rs` (HTTP publisher, checkpoint writer and
trigger worker).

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

`market_data_system --mark-url <symbol>:<instrument>:<base-url>` polls
`GET /v1/mark/<instrument>` and serves the Binance `markPriceUpdate` shape on
`<symbol>@markPrice` and `<symbol>@markPrice@1s`: `p` (mark), `i` (index), `P`
(estimated settle = mark), `r` (funding), `T` (next funding), plus additive
`epoch`, `healthy`, `reason`, `sources`, `openInterest`, `insuranceBalance` and
`fundingEpoch`. The risk fields are refreshed every `--risk-ms` (default
5000 ms, `0` disables them) from the replicated `instrument_risk` read, so a
public subscriber can show open interest/insurance/funding state without
calling the private BFF. The latest view is cached for a subscribe-time
snapshot. The terminal's contract strip and dashed chart line read this public
stream; they never call the private mark API. A live OrbStack sample
(2026-12-07) carried `p=60000`, `i=60000`, `r=0.0001`, `openInterest=0.22`,
`insuranceBalance=0` and `fundingEpoch=175` with three healthy sources.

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

## Running it

Lab MVP (mock source at 60000, so the demo orders at 60000 stay in band):

```sh
./scripts/demo-perp-mvp.sh
curl -s http://127.0.0.1:27700/v1/mark/1 | jq
```

Standalone live source:

```sh
perp-mark --ledger-addr 127.0.0.1:7200 --instrument 1 --listen 0.0.0.0:7300 \
  --live --venues binance,gate --min-sources 2 --interval-ms 1000 \
  --checkpoint-ms 60000 --risk-ms 5000 --trigger
```

One-shot probe (no ledger):

```sh
perp-mark --probe --live --venues binance,gate \
  --binance-symbol BTCUSDT --okx-inst BTC-USDT-SWAP --bybit-symbol BTCUSDT
```

Kubernetes: `k8s_control_plane/deploy/perp-btcusdt.yaml` adds the `perp-btcusdt-mark`
Deployment/Service and a NetworkPolicy. Add
`"perpMarkAddr": "perp-btcusdt-mark.match-eu-1.svc.cluster.local:7300"` to the shared `OrderSystem`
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
| published Binance/OKX/Bybit examples reproduce | parser fixtures + `docs/MARK_PRICE.md` worked example + live `--probe` sample |
