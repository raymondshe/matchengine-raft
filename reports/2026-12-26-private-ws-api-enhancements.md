# 2026-12-26 private/market-data WebSocket API enhancements

Context: `liquidity-rs` was adapted to consume private WebSocket updates for
spot/perp execution, delivery futures and options instead of polling
`/api/v1/events`, `/api/v1/assets`, `/api/v1/state` and `/api/v1/overview` on
every cycle. Measurements are from the local lab (`matchengine-order-system`
`0.0.41-latency2`, ledgers `0.0.41-fast1`) with 30 place/amend/cancel cycles
per product; raw data is in
`liquidity-rs/reports/2026-12-26-private-ws-latency-raw.json`.

The private streams work and materially improve options and notification
latency, but the following exchange-side fixes/enhancements are needed for a
high-availability, low-latency client. Priorities are P0 (correctness/HA
blocker), P1 (major latency/HA limitation), P2 (ergonomics/documentation).

## P0 — spot private resting/amended events are lost and lose clientOrderId

See the dedicated report:
`2026-12-26-private-ws-spot-order-event-race.md`.

Measured: spot resting events missing in 3/30 cycles (5/10 in an earlier
short run), amend missing in 1/30, and 22/27 delivered resting frames had
`clientOrderId: "0"` instead of the submitted id. Perp, delivery and options
were 30/30 reliable with correct ids. Until fixed, clients must keep a REST
event-reconciliation fallback active (implemented in `liquidity-rs`) even
while the spot private socket is healthy.

## P0 — desk SNAPSHOT must carry authoritative orders/positions and cursor

The desk stream (`/api/v1/private/stream?target=…&user_id=…` or listen-key
variant) starts with only:

```json
{"e":"SNAPSHOT","target":"…","user_id":2,"assets":{…}}
```

It does not include the user's open orders, perp/delivery positions, or the
last applied event cursor. A restarted or reconnecting client must make
separate REST calls (`/demo/api/state`, `/api/v1/assets`, `/api/v1/events`)
and stitch them together, which can race with new engine/ledger commits.

Requested: include an atomic user snapshot on connect/resync with:

- balances (`free`/`locked`) and perp/delivery positions,
- the user's open orders (sequence, side, price, remaining volume, tif,
  post-only) or a bounded open-order page,
- the exact `last_event_id`/ledger sequence the snapshot corresponds to,
- a replay cursor/token so subsequent events are guaranteed to be strictly
  after the snapshot (no gap, no duplicate fill ambiguity).

Options already follows this good pattern with `SNAPSHOT` + `seq`.

## P0/P1 — cursor replay and gap recovery across BFF pod failover

`EventHub` is per-BFF-pod and in-memory. When the last private subscriber for
a target disconnects, the shared watcher stops; on another BFF replica or
after retention trimming, reconnect with an older cursor receives only
`{"type":"resync","data":{"reason":"trimmed"}}` and no atomic replacement
snapshot. The client currently has to reconcile via target-wide REST
`/api/v1/events` plus `/api/v1/state`.

Requested:

1. Durable or shared (NATS/JetStream) per-user cursor replay/backfill across
   BFF replicas, or at minimum make `resync` carry the same full user snapshot
   and new cursor as a fresh connect.
2. Add a user-scoped REST event-catch-up query (for example
   `GET /api/v1/events?target=…&user_id=…&after_log_index=…&after_ordinal=…`,
   optionally `wait_ms`) so the fallback path does not have to page every
   other user's events on a busy target.
3. Clearly define whether the replay cursor is per target, per user, or
   global ledger position; expose a monotonic cursor in every asset/order/
   account frame.

## P1 — perp/delivery ACCOUNT_UPDATE has a fixed ~150 ms delay

`order_system/src/event_hub.rs` spawns the perp/delivery account refresh after
`tokio::time::sleep(150 ms)` to let the ledger ingestor catch up, then reads
`stream_perp_account_update`. Measured latency from the triggering action:

| Product | frame | n | p50 | p95 | max |
|---|---|---:|---:|---:|---:|
| perp | `ACCOUNT_UPDATE` place | 5 | 161.4 ms | 163.2 ms | 163.2 ms |
| perp | `ACCOUNT_UPDATE` cancel | 5 | 158.7 ms | 160.4 ms | 160.4 ms |
| delivery | `ACCOUNT_UPDATE` place | 5 | 178.4 ms | 247.5 ms | 247.5 ms |
| delivery | `ACCOUNT_UPDATE` cancel | 5 | 159.9 ms | 308.7 ms | 308.7 ms |

Order events on the same streams arrive at ~5–13 ms p50. This makes the
account frame unsuitable for inventory/margin reactions even on a fast REST
baseline (~1–3 ms for `/api/v1/state`).

Requested: replace the fixed sleep with an explicit ledger-commit trigger or
version wait, or emit position/balance deltas atomically with the fill/order
event. If the account snapshot must remain asynchronous, mark its source
event id/sequence and send it as soon as the commit is visible (no timer).

## P1 — reliable account updates instead of coalesced adaptive polling

`AssetHub` pushes `assets` frames from a shared per-`(target,user)` poll that
coalesces state and backs off from 1 s to 5 s idle (resetting on a match event
to a 1 s minimum cadence). Measured spot `assets` push latency:

- after place: p50 11.0 ms (n=5),
- after cancel: p50 286.1 ms, min 7.4 ms, p95 2,010 ms (n=5); a rapid
  place→cancel can even collapse into an unchanged snapshot and emit no frame.

For a latency-sensitive maker, balance/locked updates must be reliable per
state change. Requested:

- Trigger an immediate, non-coalesced balance/locked snapshot (or incremental
  balance delta) after each applied order/fill/cancel/amend commit for that
  user's affected assets; keep the adaptive poll only as idle reconciliation.
- Include a monotonically increasing balance version/seq and the causing
  `event_id`/order id so clients can drop stale/reordered frames.
- Avoid suppressing a frame solely because the final state equals the last
  pushed state when an intermediate state changed (or document that clients
  must use order events/local accounting for locked balances).

## P1 — options private stream snapshot/order coverage

Options private stream is the best-performing private path in the lab:
first `OVERVIEW_PATCH` p50 4.75 ms vs 14.26 ms for REST bound place, terminal
amend/cancel at p50 ~12 ms, account updates ~4–5 ms. Two limits remain:

1. `SNAPSHOT` carries at most `PRIVATE_OVERVIEW_ORDER_LIMIT = 50` recent
   orders. A client configured with more than 50 open orders (or recovering a
   large book) cannot reconcile exclusively from `SNAPSHOT`; it must still
   call `/options/v1/orders`. Requested: include the complete open-order set
   (or a separate open-order snapshot/page/cursor) alongside the bounded
   recent history, or make the limit configurable per request.
2. `OVERVIEW_PATCH` currently omits `removedOrders`/state for some terminal
   transitions as separate `ORDER_TRADE_UPDATE` frames. Document the exact
   guarantee that a snapshot + ordered patches reconstructs the full open
   order state, including fills/removals; consider adding explicit
   `open_orders` count/seq or an `orders_snapshot_complete` flag.

Listen-key lifecycle routes work (`POST /options/v1/private/listen-key`,
`PUT /options/v1/private/listen-key?userId=…`, `DELETE`), and
`target=options` resolves the ledger-wide options protocol. Please document
`target=options` explicitly and include an expiry/TTL (`expiresAt`/`ttlMs`)
in create/keepalive responses so clients can rotate keys before they expire.

## P1 — multi-target subscription / reduced socket count

The desk stream accepts one target per socket. A delivery maker quoting both
`btcusd-270326` and `ethusd-270326` already needs two private sockets (plus a
public market-data socket per target if it consumes `/md/ws/<symbol>`), and a
multi-product process would need one per product target. The per-user cap is
16, so current bots fit, but failover/reconnect fan-out grows linearly.

Requested: support a multiplexed user stream/subscription list (for example
`targets=a,b,c` on the desk stream with per-target `events`/cursor fields, or
one user socket carrying target-scoped frames), or document a recommended
reconnect strategy for multiple targets. Keep the single-target endpoint for
compatibility.

## P2 — document and advertise delivery/options public WS streams

Live probing showed `/md/ws` already serves:

- delivery: `<target>@bookTicker`, `<target>@markPrice@1s`,
  `<target>@trade`, `<target>@depth@100ms` (used by the new delivery engine),
- options: `<contract>@bookTicker`, `<contract>@trade`, `<contract>@depth@100ms`
  alongside `qqq@optionMarkPrice@batch`.

However `docs/API_REFERENCE.md` §6.2 tables only describe spot/perp streams and
`/info` discovery does not clearly advertise delivery mark/book availability.
Please document these symbols/streams and include them in `/info`/stream
advertisement so clients can drop the remaining REST `/api/v1/state` and
`/options/v1/mark` polls confidently.

## P2 — protocol ergonomics

- Document server heartbeat interval/close codes and confirm client-initiated
  Ping/Pong handling (implemented in `liquidity-rs` workers with a 45 s
  liveness timeout).
- Include the `assets` snapshot in `SNAPSHOT` with the same monotonic
  sequence/version as future `assets` frames.
- Add a cap/retention metric or header (oldest retained event/seq) to
  `resync`/snapshot responses so clients can alert on replay gaps.
- For `/api/v1/private/stream` errors (invalid target, listen key, admission),
  keep the JSON error envelope consistent before WebSocket upgrade and after
  upgrade (`type:"error"` vs `e:"..."`).

## Verification after exchange fixes

1. Run `python3 scripts/bench_private_ws_latency.py --products
   spot,perp,delivery,options --iterations 30` from `liquidity-rs` (pause
   `trade_sim` first; it shares probe user 2). Expected: spot missing events
   0/30 and `place_client_id_not_preserved` 0.
2. Verify reconnect across BFF pod deletion with a cursor mid-stream: no
   missed fills/orders after resync and no duplicate fill application.
3. Measure `ACCOUNT_UPDATE` after fill/cancel: expect order-event-equivalent
   latency rather than ~160 ms, and an `assets` frame after every balance
   change (no multi-second cancel lag).
