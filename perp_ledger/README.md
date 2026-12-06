# Perpetual ledger

The perp ledger is a separate OpenRaft group from the spot ledger. It owns
perp collateral, positions, perp order intents/outbox, mark checkpoints and —
in later slices — funding, liquidation and insurance. The spot ledger remains
untouched; USDT moves only through the idempotent collateral bridge.

**Status:** foundation + BFF integration + the dispatcher/ingestor vertical
slice + the position/margin core (#46d) + the #46e dispatcher/ingestor hardening
(leases, per-target coalescing, multi-target ingestor) are landed. The BFF
reserves perp margin through the ledger and returns a durable pending result;
`perp-dispatcher` is the sole engine writer and `perp-ingestor` applies ordered
engine events, so fills update positions. The core tracks isolated position
margin, realized and unrealized PnL, liquidation prices, a per-instrument risk
index, bounded funding sweeps and grouped insurance pools. Next is perp amend /
TP-SL, then the spot↔perp bridge, the index/mark service and
liquidation/ADL. **Perpetual is the next build priority.**

[![Perpetual architecture with HA design highlighted](../docs/perp-ha.png)](../docs/perp-ha.html)

*Interactive [architecture diagram](../docs/perp-ha.html) — HA modes are shown on each component.*

## What is implemented

- **Raft/WAL/snapshot:** the optimized `matchengine-raft` `LogStore` plus a
  perp state machine with its own snapshot schema (`MRPPSNAP`, v3), CRC,
  atomic temp-file rename and directory fsync.
- **Wire schema v3:** versioned postcard commands/responses. It is not the spot
  ledger's v6 and the two services roll independently. Snapshot/wire v3 adds
  replicated outbox leases; v2 added funding state/sweeps, grouped insurance
  pools and the position/risk core. Older snapshots are rejected (pre-release,
  wipe the perp data directory).
- **Instruments:** `InstrumentSpec` with price/qty ticks, leverage/margin tiers,
  funding parameters, fees, position/order caps, price band and insurance pool.
- **Collateral:** perp available/held USDT buckets and holds.
- **Bridge half:** `CreditCollateral` / `DebitCollateral` are idempotent by
  `transfer_id`. The spot escrow/transfer worker is a later slice.
- **Perp intents/outbox:** `PlacePerpIntent` reserves isolated margin and
  creates the order + submit outbox; `BindPerpOrder`,
  `RejectPerpOrder`/`CancelPerpOrder`/`ExpirePerpOrder`, and
  `CancelPerpIntent` are supported.
- **Engine events:** ordered `ApplyPerpEvents` with the margin lifecycle:
  increase/reduce/flip, price-weighted entry, realized PnL, fees, hold→position
  margin movement, proportional margin release on partial close, per-target
  cursor and fill dedupe.
- **Position/risk core (schema v2):** per-position isolated margin, entry and
  realized PnL, liquidation price from the maintenance-margin tier, a separate
  long/short per-instrument liquidation index ordered by price, liquidation
  candidates nearest the mark, incremental open-interest/position counts, and
  insurance-pool registration.
- **Funding:** a price-weighted cumulative funding index per instrument and
  bounded, resumable `BeginFundingSweep`/`SettleFundingChunk`/`EndFundingSweep`
  commands. Sweeps advance a deterministic user cursor in chunks, are
  idempotent by `chunk_id`, reject stale epochs and settle only the index delta
  against each position's isolated margin (the funding account is the zero-sum
  counterparty). A fill also settles the position's accrued funding before it
  changes size, so a close cannot escape the epoch.
- **Marks:** `SetMarkCheckpoint` is an optional coarse read/backstop record.
  Normal placements/fills carry **no mark**; a future risk decision carries the
  mark it used. Mark ticks are never a WAL stream.
- **Read surface:** account, order, position(s), positions for a user,
  instrument, mark, risk (with optional mark), instrument risk (mark/funding/
  insurance/open interest/position count), liquidation candidates, funding,
  funding sweep, insurance, pending outbox and stats through `LedgerApi.Read`.
- **Client:** `perp_ledger::client::PerpLedgerClient` (submit/batch, account,
  order, order-by-sequence, instrument, positions, mark and event apply) is
  used by the order-system BFF for `perpLedgerAddr` targets.
- **Dispatcher:** `perp-dispatcher` claims a bounded pending submit/cancel page
  through the replicated `ClaimOutbox` lease, groups records by engine target,
  coalesces each target group into one engine `Batch` (up to 128 requests), and
  commits the resulting binds/rejects/cancels in one ledger `Batch`. The lease
  is renewed by its owner and reclaimable after expiry, so dispatcher replicas
  cannot both own a record before a leader change/restart. The deterministic
  `perp-intent:<id>`/`perp-cancel:<id>:<seq>` keys make a retry safe.
- **Ingestor:** `perp-ingestor` consumes the engine event log through the gRPC
  `MatchEngineApi.Events` RPC, converts `MatchEvent` pages to `ApplyPerpEvents`
  and persists the cursor. `PerpIngestorSet` runs many per-target ingestors in
  one process with a bounded poll fan-out; the binary takes repeated
  `--ingest target=engine_addr=engine_id=instrument` mappings. It retries an
  unbound sequence within a bind grace.

## Commands

```text
Noop
ConfigureInstrument { spec }
CreditCollateral { transfer_id, user, asset, amount }
DebitCollateral { transfer_id, user, asset, amount }
PlacePerpIntent { order_id, client_key, user, instrument, side, price,
                  volume, leverage, reduce_only, hold_id, hold_amount, engine_order }
CancelPerpIntent { order_id }
BindPerpOrder { order_id, engine_id, engine_sequence }
RejectPerpOrder / CancelPerpOrder / ExpirePerpOrder { order_id }
ApplyPerpEvents { target, engine_id, events }
SetMarkCheckpoint { epoch, marks }
BeginFundingSweep { instrument, funding_epoch, funding_index, timestamp_ms }
SettleFundingChunk { instrument, funding_epoch, chunk_id, funding_index, max_positions }
EndFundingSweep { instrument, funding_epoch }
ClaimOutbox { worker, now_ms, lease_ms, limit, targets }
Batch { commands }
```

`ApplyPerpEvents` resolves order sequences to perp orders. A fill updates both
the taker and the maker order/position; a terminal event releases the remaining
order hold. The page is validated before mutation so a bad sequence does not
leave a partial cursor.

## Run

Perp ledger:

```sh
cargo run --bin perp-ledger -- \
  --id 1 \
  --api-addr 127.0.0.1:7200 \
  --raft-addr 127.0.0.1:7201 \
  --data-dir /tmp/matchengine-perp-ledger \
  --init
```

Dispatcher (sole engine writer) and ingestor (ordered fills → positions):

```sh
cargo run --bin perp-dispatcher -- \
  --ledger-addr 127.0.0.1:7200 \
  --engine 1=127.0.0.1:21003=1

cargo run --bin perp-ingestor -- \
  --ledger-addr 127.0.0.1:7200 \
  --engine 127.0.0.1:21003 \
  --engine-id 1 \
  --target 1 \
  --instrument 1
```

One ingestor process can cover many targets:

```sh
cargo run --bin perp-ingestor -- \
  --ledger-addr 127.0.0.1:7200 \
  --ingest 1=127.0.0.1:21003=1=1 \
  --ingest 2=127.0.0.1:21004=1=2
```

Start the ingestor before placing the first perp order, or pass
`--start-at-oldest`; without a persisted cursor the default starts at the
engine tail. Dispatcher `--worker-id`/`--lease-ms` tune the replicated claim.

The API is the gRPC `LedgerApi` (protobuf envelope, postcard payloads). The
optional `Read` key surface is JSON for operator/UI reads:

```text
stats
instrument:<id>
position:<user>:<instrument>
positions:<user>
account:<user>:<asset>
mark:<instrument>
funding:<instrument>
funding_sweep:<instrument>:<epoch>
insurance:<pool>
instrument_risk:<instrument>
risk:<user>:<instrument>[:<mark>]
liquidations:<instrument>:<mark>:<limit>
outbox:<limit>
```

## Verify

```sh
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
cargo bench --bench positions
```

The end-to-end tests cover two paths: the gRPC state-machine path (configure,
credit, place/bind, apply a fill, read both positions and the risk/funding
surface, chunked funding, snapshot/restart) and the full
dispatcher→engine→ingestor→position pipeline (`perp_pipeline.rs`), including
two targets on two engines dispatched and ingested by one process with one
engine batch per target. `target_scale.rs` claims/binds 1,000 targets and
advances 1,000 per-target cursors. Unit tests cover the margin lifecycle (open,
partial close, flip, liquidation price), funding chunk idempotence/conservation,
liquidation-index ordering, deterministic replay hashing and lease
renew/expiry/target-filter behavior.

`cargo bench --bench positions` builds 1,000,000 canonical positions and reports
the derived-index restore, canonical state hash, bounded/wide liquidation
queries, a 10,000-position funding chunk and fill apply p50/p99. On the
development host the fill apply path measured p50 0.75 µs / p99 1.13 µs, the
10k funding chunk 5.18 ms, the 1M-position index rebuild 301 ms and a 128-byte
position record (~122 MiB raw for 1M positions before index overhead).

The 1,000-target debug test measured 9.4 ms setup, 0.9 ms claim+bind, 1.0 ms
per-target cursor fan-out and 32 ms state-hash+reload on the development host.

## Next slices (priority order)

1. **#46e remainder** — perp amend, the mark-based TP/SL decision log and the
   D21 sequence→cell router/cross-cell protocol; leases, per-target coalescing,
   the multi-target ingestor and 1,000-target evidence are landed.
2. **Spot escrow + collateral bridge worker** — idempotent spot↔perp transfers
   and escrow-vs-liability reconciliation.
3. **Index/mark service + funding/liquidation/ADL** — live marks, incremental
   liquidation, bankruptcy price, grouped insurance and `decision_id` replay
   (decision-gated by D2/D4/D6/D8).
4. **`PerpLedgerService` control-plane CRD** and the perp terminal flow.
