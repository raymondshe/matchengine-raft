# ♾️ Perpetual service

> **Top-level service:** Perpetual · **Shared peers:** [Spot](../README.md#spot-service) ·
> [matching engine](../match_engine/README.md) · [market data](../market_data_system/README.md) ·
> [order entry](../order_system/README.md) · [trading terminal](../trading_terminal/README.md) ·
> [control plane](../k8s_control_plane/README.md)

The Perpetual service is a complete USDT-margined linear perpetual exchange. A separate Raft ledger
owns collateral, positions and risk; a mark/funding/liquidation pipeline manages the market; and a
dispatcher→engine→ingestor path turns perp intents into positions. USDT moves between the spot and
perp ledgers only through an idempotent collateral bridge, so the two services roll and fail
independently.

**Status:** the V1 vertical slice is landed and lab-exercised — the position/margin core (#46d), the
dispatcher/ingestor hardening with leases, per-target coalescing, multi-target ingest, amend and the
D21 sequence→cell router (#46e), the collateral bridge (#46b), the live index/mark service and
trigger worker (#46c), and funding, liquidation/insurance/ADL, engine-order ADL, the backstop auction,
the 100k drill and the published latency SLO (#46f). The perp operations gap is closed: the ledger
serves `/health`, `/ready` and `/metrics`, the renderer wires HTTP probes and scrape annotations, and
every perp binary drains on SIGTERM. Router/ingestor scale (#46p) is landed; the next work is
user-range routing and D19 portfolio-margin exploration. The #43 ledger scale/storage design is
shared with the spot ledger (same store/cell/migration contract; separate Raft group, wire/snapshot
version and release train) and its implementation is deferred:
[`docs/LEDGER_SCALE_DESIGN.md`](../docs/LEDGER_SCALE_DESIGN.md). **Options are the next product build
priority** across the platform (see the
[options survey](../docs/options/OPTIONS_SYSTEM_SURVEY.md)); perp work continues alongside.

[![Perpetual architecture with HA design highlighted](../docs/perp/perp-ha.png)](../docs/perp/perp-ha.html)

*Interactive [architecture diagram](../docs/perp/perp-ha.html) — HA modes are shown on each component.*

## 🗺️ Service map

The service is one product slice over the shared Raft platform:

| Piece | What it does | Where |
|---|---|---|
| **Perp ledger** | Raft state machine: instruments, USDT collateral/holds, positions, isolated margin, funding, insurance, conditionals, liquidation/ADL, bridge transfers and bindings | this README |
| **`perp-dispatcher`** | Sole engine writer. Claims pending submit/cancel/amend records under a replicated lease, groups by engine target and coalesces one engine `Batch` + one ledger `Batch` | this README · [run](#run) |
| **`perp-ingestor`** | Ordered fill/lifecycle ingestion; `PerpIngestorSet` covers many targets and the D21 `PerpRouter` splits cross-cell fills into idempotent postings | this README · [run](#run) |
| **`perp-mark`** | Multi-venue index/mark, NATS publisher, optional checkpoint and live TP/SL trigger worker | this README · [mark price](../docs/perp/MARK_PRICE.md) |
| **`perp-funding`** | Funding-rate producer and chunked sweep driver | this README · [liquidation and funding](../docs/perp/LIQUIDATION_AND_FUNDING.md) |
| **`perp-liquidator`** | Liquidation auction proposer with exact per-instrument/cell/notional budgets | this README · [liquidation and funding](../docs/perp/LIQUIDATION_AND_FUNDING.md) |
| **`perp-bridge`** | Spot escrow ↔ perp collateral worker with reconciliation and the `bridge_not_backed` gate | this README · [perpetual MVP](../docs/perp/PERPETUAL_MVP.md) |
| **`perp-cli`** | Read/admin CLI for instruments, accounts, positions, funding, liquidations, risk orders, backstop and membership | this README |
| **Order entry BFF** | Reserves perp margin via `PlacePerpIntent`, returns a durable pending intent and exposes wallet/positions/risk | [`order_system/`](../order_system/README.md) |
| **Matching engine** | Executes the perp order as a normal limit/market/reduce-only engine order | [`match_engine/`](../match_engine/README.md) |
| **Market data / terminal** | Book, trades, public `markPrice`, funding/risk panels and TP/SL UI | [`market_data_system/`](../market_data_system/README.md) · [`trading_terminal/`](../trading_terminal/README.md) |
| **Control plane** | `PerpLedgerService`, dedicated engine shard, workers, rollouts, HTTP probes and `/metrics` scrape | [`k8s_control_plane/`](../k8s_control_plane/README.md) |

## 🔄 Lifecycle at a glance

```text
spot USDT
   │ perp-bridge deposit (idempotent, replicated transfer table)
   ▼
perp collateral ── PlacePerpIntent (reserve isolated margin + submit outbox)
   │                         │
   │                         ├─ perp-dispatcher (sole engine writer; ClaimOutbox lease)
   │                         │    └─ engine Batch (limit/market, reduce-only, amend)
   │                         │         └─ BindPerpOrder
   │                         ▼
   │                  perp-ingestor / D21 router (ordered fills)
   │                         └─ ApplyPerpEvents / ApplyPerpPostings
   ▼
position + margin + entry/realized/unrealized PnL
   ├─ perp-mark ──► mark/index, price band, TP/SL triggers
   ├─ perp-funding ──► cumulative funding index, 10k-position chunks
   └─ perp-liquidator ──► auction, engine-order ADL, insurance backstop
```

- **Margin:** isolated per `(user, instrument)`; a fill moves the order hold into position margin,
  partial close releases margin proportionally and full close releases the entire claim. Reduce-only
  cannot flip the position, and sibling reduce-only volume is reserved through a derived index.
- **Risk:** mark-based price bands and a stale/unhealthy mark gate; `bridge_not_backed` blocks new
  risk while the spot escrow is short; cancels and reductions continue.
- **PnL:** price-weighted entry, realized/unrealized PnL, liquidation price from the
  maintenance-margin tier, incremental open interest and position counts.
- **Funding:** `clamp(venue_rate + interest, ±cap) * interval / 8h`, cumulative price-weighted index,
  resumable `BeginFundingSweep`/`SettleFundingChunk`/`EndFundingSweep`.
- **Liquidation:** partial-first auction at the mark band edge, engine-order ADL counterparties at the
  bankruptcy price, an insurance-vault backstop for residual, and an insurance → ADL → socialized-loss
  waterfall.
- **TP/SL:** mark-triggered conditional orders with bounded, idempotent decisions carrying
  `mark_epoch`/`mark`/`position_seq`.
- **Bridge:** spot user → escrow → perp collateral (deposit) and the reverse (withdraw), every leg
  idempotent and crash-resumable.

## ♾️ The perp ledger

- **Raft/WAL/snapshot:** the optimized `matchengine-raft` `LogStore` plus a
  perp state machine with its own snapshot schema (`MRPPSNAP`, v8), CRC,
  atomic temp-file rename and directory fsync. Snapshots use the log-count
  policy plus a periodic timer (`--snapshot-interval-ms`, default 30 min, 0
  disables; it skips a node with no newly applied entries), and each voter
  accepts a configurable received-snapshot cap (`--max-snapshot-bytes`,
  default 256 MiB). The builder clones the state once under the apply lock and
  moves that copy into the blocking encoder; at 1M positions the bench measures
  ~66 ms clone, ~190 ms canonical encode and a 49.6 MiB body. Snapshot v7 added
  the terminal-retention watermark; v8 adds the engine-order ADL/backstop
  auction semantics with an unchanged body shape, and v7/v6 snapshots load.
  Terminal orders, conditionals and bridge transfers are capped at 100,000
  each; `seen_fills` is a 262,144-event ring plus a cursor skip, and pending
  outbox records are indexed per target for claims.
- **Wire schema v8 / snapshot v8:** versioned postcard commands/responses. It is
  not the spot ledger's schema and the two services roll independently. Wire v8
  appends `StartLiquidationAuction` after the existing variants (old log entries
  keep their indices); snapshot v8 keeps the v7 body and adds the auction
  semantics, so v7 snapshots load unchanged. v7 added terminal-order/
  conditional/bridge retention and the persisted `terminal_watermark`; v6 adds
  the collateral-bridge transfer table
  and backing observations; v5 added
  conditional TP/SL orders, bounded decisions, target status, router bindings
  and cross-cell postings; v4 added amend intents/confirmations and pending
  amend state; v3 added replicated outbox leases; v2 added funding
  state/sweeps, grouped insurance pools and the position/risk core. Older
  snapshots are rejected (pre-release, wipe the perp data directory).
- **Instruments:** `InstrumentSpec` with price/qty ticks, leverage/margin tiers,
  funding parameters, fees, position/order caps, price band and insurance pool.
- **Collateral:** perp available/held USDT buckets and holds.
- **Collateral bridge:** `CreditCollateral` / `DebitCollateral` are idempotent
  by `transfer_id`, and the durable `BridgeTransfer` table tracks each stage.
  `perp-bridge` moves a spot user's USDT to a reserved spot escrow user and
  then credits perp collateral (deposit), or debits perp collateral and pays
  the spot user from escrow (withdraw). The spot leg uses the existing
  `Withdraw`/`Deposit` commands, whose external refs are namespaced under the
  high bit (`BRIDGE_REF_NAMESPACE`) so the spot ledger image/version is
  untouched. Every leg is idempotent, so a worker crash/restart resumes
  without double-moving funds. The worker records `spot_escrow` vs perp user
  liability every reconciliation; an under-backed asset rejects new
  non-reduce-only risk with `bridge_not_backed`, while cancels and reductions
  continue. Pending/failed/stuck transfers are exposed for alerting.
- **Perp intents/outbox:** `PlacePerpIntent` reserves isolated margin and
  creates the order + submit outbox; `BindPerpOrder`,
  `RejectPerpOrder`/`CancelPerpOrder`/`ExpirePerpOrder`, and
  `CancelPerpIntent` are supported. The embedded `engine_order` must be a
  matching base-quantity limit or market order; a market intent carries the
  reference price used to size the hold while the engine order has no price.
  Base volume, reduce-only close/reduce and limit/market orders are supported;
  stopped, trailing, pegged, quote-volume, market-to-limit and iceberg shapes
  are rejected because the ingestor binds exactly one engine sequence per
  order.
- **Engine events:** ordered `ApplyPerpEvents` with the margin lifecycle:
  increase/reduce/flip, price-weighted entry, realized PnL, fees, hold→position
  margin movement, proportional margin release on partial close, per-target
  cursor and fill dedupe.
- **Position/risk core (introduced in schema v2):** per-position isolated margin, entry and
  realized PnL, liquidation price from the maintenance-margin tier, a separate
  long/short per-instrument liquidation ladder ordered by price, liquidation
  candidates nearest the mark, incremental open-interest/position counts, and
  insurance-pool registration. A derived `(user, instrument)` index serves
  per-user reads without scanning the cell, and the liquidation ladder updates
  in place when a proportional close keeps the same price (the same pattern as
  a partially filled maker in the engine book).
- **Funding:** a price-weighted cumulative funding index per instrument and
  bounded, resumable `BeginFundingSweep`/`SettleFundingChunk`/`EndFundingSweep`
  commands. Sweeps advance a deterministic user cursor in chunks, are
  idempotent by `chunk_id`, reject stale epochs and settle only the index delta
  against each position's isolated margin (the funding account is the zero-sum
  counterparty). A fill also settles the position's accrued funding before it
  changes size, so a close cannot escape the epoch.
- **Marks:** `SetMarkCheckpoint` is an optional coarse read/backstop record.
  A checkpoint also sweeps resting risk-increasing orders outside the
  instrument price band (normal cancel outbox; reduce-only orders are never
  swept). Normal placements/fills carry **no mark**; a risk/trigger decision
  carries the mark it used. Mark ticks are never a WAL stream. `perp-mark`
  (`src/mark.rs`, `src/bin/perp-mark.rs`) aggregates independent venue quotes,
  filters outliers/quorum, computes `median(P1, P2, P3)` (basis EMA,
  funding-time basis, contract reference), publishes the latest view on
  `<prefix>.mark.<instrument>` over Core NATS and `GET /v1/mark/{id}`, and can
  write checkpoints and trigger conditionals. The market-data service
  subscribes to the subject for the public mark/index stream and keeps the
  HTTP API as its fallback, so the terminal never calls the private risk path.
  The BFF rejects a stale, unhealthy or
  out-of-band risk-increasing perp placement before the ledger or engine write;
  reduce-only orders skip the gate. See
  [`docs/perp/MARK_PRICE.md`](../docs/perp/MARK_PRICE.md).
- **Funding producer (#46f):** `perp-funding` computes
  `clamp(venue_rate + interest, ±cap) * interval / 8h`, the next cumulative
  price-weighted index and drives `BeginFundingSweep`/`SettleFundingChunk`/
  `EndFundingSweep`. A restart resumes from `last_chunk + 1`; a payer is capped
  at margin and the funding-account shortfall is covered by the insurance/ADL
  waterfall at `EndFundingSweep`.
- **Liquidation/insurance/ADL (#46f):** `StartLiquidationAuction` (used by
  `perp-liquidator`) validates the mark epoch, position sequence, health and
  volume, caps the IOC to the position size minus the user's working reduce-only
  volume, computes the bankruptcy price and creates one reduce-only IOC order at
  the mark band edge. Before that IOC it creates engine-order ADL counterparties
  at the bankruptcy price (derived side/rank index, updated incrementally and
  rebuilt only on load or a >1% checkpoint move) and an insurance-vault
  backstop order owned by `BACKSTOP_USER` for any residual. The counterparty
  foregone profit absorbs the deficit, so a matched auction settles at current
  equity without an insurance draw. `perp-liquidator` sweeps unfilled auction
  orders after `--risk-order-ttl-ms` through the `risk_orders` read. The simple
  `StartLiquidation` command keeps the pre-auction path; when the auction cannot
  fill, the actual-vs-settlement delta goes to the grouped insurance pool, then
  profitable positions ranked by leveraged PnL (ADL margin clawback), then a
  pro-rata socialized loss. `FundInsurance` seeds a pool; `perp-cli backstop`
  reads the vault. See [`docs/perp/LIQUIDATION_AND_FUNDING.md`](../docs/perp/LIQUIDATION_AND_FUNDING.md).
- **Ingest recovery:** an unbound lifecycle event (cancel/rest/reject/expire/
  trigger) is ignored and advances the cursor; a fill for an unbound sequence
  still waits for the bind grace and then closes the target. This prevents a
  cancel from an order the ledger never tracked (for example during a roll)
  from permanently closing the market.
- **Conditional TP/SL (v5):** `PlacePerpConditional` stores a mark-triggered
  take-profit/stop-loss with its own hold and a per-instrument ordered trigger
  index. `TriggerPerpConditional` logs a bounded, idempotent decision carrying
  `mark_epoch`/`mark`/`position_seq`, then reuses the conditional's hold and
  pushes an ordinary submit through the outbox. A stale mark epoch, stale
  position sequence or a mark that has not crossed is rejected before mutation;
  a duplicate `decision_id` is idempotent and a second decision for an already
  triggered conditional conflicts. `CancelPerpConditional` releases the hold.
  `TriggerSource::Last` is refused: last-price stops stay in the engine. The
  v1 perp intent path rejects stop-shaped engine orders until the ingestor can
  bind stop-child sequences. Reduce-only placements, amends and triggers
  reserve sibling open volume through a derived `(user, instrument, side)`
  index (O(1), rebuilt on load), and a fill that would flip a reduce-only
  position is rejected before the order is mutated; the runtime
  active-liquidation index keeps a mass-crash
  scan O(1) per decision. The `conditional`, `conditionals`, `triggerable` and
  `decision` JSON reads render 128-bit ids as strings, so BFF-generated ids
  never overflow serde_json.
- **D21 router (v5):** every bind records `(target, engine_sequence, cell)` in
  an append-only binding log. `PerpRouter` consumes each engine stream once,
  resolves sequences through every cell's binding log, applies same-cell pages
  atomically through `ApplyPerpEvents` and splits cross-cell fills into two
  idempotent `ApplyPerpPostings` (taker/maker role, own fee). Each page advances
  a page-aligned cursor on every owning cell; a sequence unbound past the grace
  window, a rejected page or an expired cursor moves the target close-only on
  every cell. A restart resumes from the minimum cell cursor and skips cells
  that already applied the page; a restarted worker that sees the replicated
  close-only gate stays halted until an operator clears it after
  reconciliation.
- **Read surface:** account, order, position(s), positions for a user,
  instrument, mark, risk (with optional mark), instrument risk (mark/funding/
  insurance/open interest/position count), liquidation candidates, conditional
  order, decision (JSON-safe ids), triggerable page (JSON-safe ids), target status, router bindings and
  `bindings_page` (retained page plus watermark), posting
  idempotency, bridge transfer, pending transfers, bridge stats, bridge
  liability/backing, funding, funding sweep, insurance, pending outbox and
  stats through `LedgerApi.Read`.
- **Client:** `perp_ledger::client::PerpLedgerClient` (submit/batch, account,
  order, order-by-sequence, instrument, positions, mark, conditionals,
  `GetUserState`, trigger/cancel conditional, bindings, cross-cell postings and
  bridge transfer/backing helpers) is used by the order-system BFF for
  `perpLedgerAddr` targets. It is leader-aware: a `leader-addr` redirect is
  followed and cached, `connect_lazy_uris` provides member fallback, and the
  last applied sequence travels as `min_seq` so a lagging follower cannot serve
  stale state. `tests/perp_ha.rs` kills the elected leader of a three-voter
  cluster and proves reads, writes, `ClaimOutbox` and `SubmitBatch` continue
  through the new leader; it also starts one voter, adds two learners through the
  admin RPCs, changes the voter set and kills the resulting leader. The OrbStack
  lab runs three perp-ledger voters with `walSync: true`; scale an existing cell
  with `perp-cli add-learner`/`change-membership`, and delete a voter gracefully
  (a force delete on the same local-path PVC can start the replacement before the
  PID-1 process exits and corrupt the WAL). `tests/perp_router_ha.rs` extends the same recovery to
  the D21 router: a two-cell cross-cell fill still applies both clearing postings
  after one cell's cached leader is killed, and a second fill continues through
  the new leader.
- **Dispatcher:** `perp-dispatcher` claims a bounded pending submit/cancel/amend
  page through the replicated `ClaimOutbox` lease, groups records by engine
  target, coalesces each target group into one engine `Batch` (up to 128
  requests), and commits the resulting binds/rejects/cancels in one ledger
  `Batch`. While idle it waits on the ledger's applied-sequence watch
  (`AwaitPending`, `--await-pending-ms`, default 1000, 0 = off) and only writes
  `ClaimOutbox` when a preview page is non-empty; an older ledger without the
  RPC falls back to the fixed poll. An accepted amend leaves confirmation to
  the ingestor so a fill that precedes the `Amended` event still applies the
  old terms. The lease is renewed by its owner and reclaimable after expiry, so
  dispatcher replicas cannot both own a record before a leader change/restart.
  The deterministic `perp-intent:<id>`/`perp-cancel:<id>:<seq>` keys make a
  retry safe.
- **Ingestor:** `perp-ingestor` consumes the engine event log through the gRPC
  `MatchEngineApi.Events` RPC, converts `MatchEvent` pages to `ApplyPerpEvents`
  and persists the cursor. It confirms a pending amend when the replicated
  `Amended` event matches, and binds a re-priced order under its new sequence.
  `PerpIngestorSet` runs many per-target ingestors in one process with a
  bounded poll fan-out; the binary takes repeated
  `--ingest target=engine_addr=engine_id=instrument` mappings. It retries an
  unbound sequence within a bind grace. With repeated
  `--cell cell=ledger_addr` mappings the same binary runs the D21
  `PerpRouter`/`RouterSet` instead of a single-cell ingestor.
- **Ingestor/router scale (#46p):** `PerpIngestorSet` and `RouterSet` run one
  tick loop per target behind a shared `--max-inflight` permit budget, so one
  target waiting out its 5 s unbound grace does not hold back another target. A routed page honors
  `--page-limit` up to 1,000 (the former 64-page clamp is gone), applies
  independent cells with bounded `--cell-concurrency` (default 16), and reads
  `bindings_page:<after_seq>:<limit>` so each refresh carries the replicated
  binding watermark. Local sequence→cell entries at or below that watermark are
  pruned in append order, not by scanning the whole map. `ApplyPerpEvents` carries
  an `Arc<Vec<PerpEvent>>` and the single-cell ingestor builds one command per
  page, so unbound retries reuse the page; the postcard field shape is unchanged
  and a compatibility test pins it. The 100-target × 500-event routing fixture
  measures sub-millisecond p99 (about **0.3–0.4 ms**) at both 1 and 10 cells
  (`ten_cells_hundred_targets_keep_page_routing_flat`); the slot scheduler test
  proves a 250 ms stalled target no longer delays later targets
  (`bounded_slots_refill_around_a_stalled_target`).

## ⌨️ Commands

```text
Noop
ConfigureInstrument { spec }
CreditCollateral { transfer_id, user, asset, amount }
DebitCollateral { transfer_id, user, asset, amount }
PlacePerpIntent { order_id, client_key, user, instrument, side, price,
                  volume, leverage, reduce_only, hold_id, hold_amount, engine_order }
PlacePerpConditional { order_id, client_key, user, instrument, side, price,
                       volume, leverage, reduce_only, trigger_kind,
                       trigger_price, trigger_source, engine_order }
CancelPerpConditional { order_id }
TriggerPerpConditional { decision_id, order_id, trigger_kind, position_seq,
                         mark_epoch, mark, reason, evidence }
CancelPerpIntent { order_id }
AmendPerpIntent { order_id, new_price, new_volume, new_hold_amount }
BindPerpOrder { order_id, engine_id, engine_sequence, cell }
ConfirmAmend { order_id }
RejectAmend { order_id }
AckAmendDispatch { order_id }
RejectPerpOrder / CancelPerpOrder / ExpirePerpOrder { order_id }
ApplyPerpEvents { target, engine_id, events }
ApplyPerpPostings { target, engine_id, cursor, postings }
SetTargetStatus { target, close_only, reason }
BeginBridgeTransfer { transfer_id, user, asset, amount, direction, now_ms }
AdvanceBridgeTransfer { transfer_id, to, now_ms }
FailBridgeTransfer { transfer_id, reason, now_ms }
SetBridgeBacking { asset, spot_escrow, liability, reason, now_ms }
SetMarkCheckpoint { epoch, marks }
BeginFundingSweep { instrument, funding_epoch, funding_index, timestamp_ms }
SettleFundingChunk { instrument, funding_epoch, chunk_id, funding_index, max_positions }
EndFundingSweep { instrument, funding_epoch }
ClaimOutbox { worker, now_ms, lease_ms, limit, targets }
Batch { commands }
```

`ApplyPerpEvents` resolves order sequences to perp orders in one cell. A fill
updates both the taker and the maker order/position; a terminal event releases
the remaining order hold. The page is validated before mutation so a bad
sequence does not leave a partial cursor. `ApplyPerpPostings` carries one cell's
side of a routed page: each posting has its own event id/role/fee, the cursor is
page-aligned, and at most one posting per cell per engine event is applied
(duplicates are skipped).

<a name="run"></a>
## 🚀 Run

For a running laptop demo that includes the spot ledger, engines, BFF, terminal and the spot/perp
simulators, see
[docs/RUNBOOK.md](../docs/RUNBOOK.md#spot-and-perpetual-simulators).

Perp ledger:

```sh
cargo run --bin perp-ledger -- \
  --id 1 \
  --api-addr 127.0.0.1:7200 \
  --raft-addr 127.0.0.1:7201 \
  --status-addr 127.0.0.1:7202 \
  --data-dir /tmp/matchengine-perp-ledger \
  --init
```

A follower redirect derives the leader API port as `raft_port - --api-port-offset`;
the offset defaults to the local `raft_port - api_port` (1 for Kubernetes Raft 7201 → API 7200,
100 for a same-host Raft 7200/API 7100 layout). Explicit `0` keeps the uniform API-port fallback.

### Status, metrics and shutdown

`--status-addr` (env `PERP_STATUS_ADDR`) serves the internal HTTP status listener:

| Path | Meaning |
|---|---|
| `/health` | 200 while the Raft core is running; 503 after it stops. Liveness probe. |
| `/ready` | 200 only with a running core, a known leader and an applied state machine; 503 on a leaderless or stopped node. Readiness probe. |
| `/metrics` | Prometheus text: Raft term/log/applied/snapshot/leader/voters, quorum-ack and leader-contact age, state `seq`, accounts/holds/instruments/positions/orders/conditionals/decisions/bindings, pending outbox/leases, funding sweeps, insurance pools, liquidations, bridge pending/complete/failed, and the submit/await-pending counters. |

The listener is read-only and internal-only; it does not expose the spot ledger console or any write
action. The Kubernetes renderer adds the status port, HTTP startup/readiness/liveness probes and the
`prometheus.io` scrape annotations to the `PerpLedgerService` StatefulSet, and the operator/NetworkPolicy
admits the observability namespace to it. All perp binaries now drain on SIGTERM as well as SIGINT, so
a pod roll exits promptly instead of waiting out `terminationGracePeriodSeconds`; the ledger stops the
status listener, aborts the snapshot timer and shuts Raft down before exiting.

Funding producer and liquidation proposer:

```sh
cargo run --bin perp-funding -- \
  --ledger-addr 127.0.0.1:7200 --mark-addr 127.0.0.1:7300 \
  --instrument 1 --interval-ms 60000 --chunk 10000 --settle-on-start --rate 0.01

cargo run --bin perp-liquidator -- \
  --ledger-addr 127.0.0.1:7200 --mark-addr 127.0.0.1:7300 \
  --instrument 1 --target-health 1.25 --budget 16 \
  --cell-budget 64 --notional-budget 500000 \
  --risk-order-ttl-ms 60000 --risk-sweep-ms 5000
```

`--budget` caps new decisions per instrument per scan; `--cell-budget` caps the whole scan across
instruments and `--notional-budget` caps the quote notional of accepted decisions per scan. The
notional budget is charged only when a decision is submitted (or counted in `--dry-run`), so a
rejected/illiquid candidate does not consume it. Up to 128 decisions are collected into one
`PerpCommand::Batch` entry per submission; each decision's notional is reserved before the write
and refunded if the ledger rejects it. `perp-funding` settles 10,000 positions per
`SettleFundingChunk` by default.

`perp-cli` now exposes `funding`, `funding-settle`, `liquidations`,
`liquidate` (with `--auction`), `risk-orders`, `backstop`, `insurance`,
`fund-insurance`, `target-status`, `open-target`, `order-by-sequence`, `order`,
`pending-outbox`, `cancel`, `add-learner`, `change-membership`, `transfer-leader`
and `cluster` for admin/read/demo use. `open-target` clears a replicated
close-only gate after the ingestor has been fixed/restarted.

Dispatcher (sole engine writer) and ingestor (ordered fills → positions):

```sh
cargo run --bin perp-dispatcher -- \
  --ledger-addr 127.0.0.1:7200 \
  --engine 1=127.0.0.1:21003=1 \
  --cell 0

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
engine tail. Dispatcher `--worker-id`/`--lease-ms` tune the replicated claim and
`--cell` sets the owner cell recorded on every bind. Multi-target runs use
`--max-inflight` (default 256) to refill target slots as they finish; router runs
add `--cell-concurrency` (default 16) for bounded per-page cell writes.

Index/mark service and live trigger worker:

```sh
# Live multi-venue source; publish the latest view to NATS and :7300,
# checkpoint every minute, trigger mark-based TP/SL conditionals once per second.
# Publishing, trigger/checkpoint and the --risk-ms snapshot run as separate tasks;
# one trigger pass batches up to 128 decisions and pages up to eight triggerable pages.
cargo run --bin perp-mark -- \
  --ledger-addr 127.0.0.1:7200 --instrument 1 --listen 0.0.0.0:7300 \
  --nats-url nats://127.0.0.1:4222 --nats-subject-prefix md.eu-1.perp \
  --live --venues binance,okx,bybit,gate --min-sources 2 --interval-ms 1000 \
  --checkpoint-ms 60000 --trigger

# One-shot source probe without a ledger. `--proxy` routes Binance/OKX/Bybit
# through an HTTP proxy; Gate.io is always fetched directly.
cargo run --bin perp-mark -- --probe --live --venues binance,okx,bybit,gate \
  --proxy http://127.0.0.1:10903

# Deterministic lab mock (no --live).
cargo run --bin perp-mark -- --probe
```

A perp `OrderSystem` target sets
`"perpMarkAddr": "<host>:7300"` to enable the pre-trade gate. See
[`docs/perp/MARK_PRICE.md`](../docs/perp/MARK_PRICE.md) for the formula, source policy,
error codes and the worked example.

Lab order-flow simulator:

```sh
python3 ../scripts/perp-sim.py \
  --bff http://orders.match-eu-1.example \
  --mark-url http://terminal.match-eu-1.example/md/ready \
  --maker-user 1 --taker-user 2 \
  --levels 6 --size 0.001 --max-position 0.005 \
  --spread 10 --step 10 --requote 20 --trade-every 3
```

The simulator reads the live mark, keeps a two-sided maker **ladder** around it
(`--levels` price levels per side, spaced by `--step`), and sends small market
orders from a taker user. It quantizes prices to the 0.01 tick, stays inside the
instrument price band, alternates opening to `--max-position` and closing in
`--size` steps, and tops up perp collateral from spot through the BFF when free
USDT is low. The ladder refills only the level that filled; a full re-quote
happens when the mark moves beyond `--requote`. `--dry-run --once` prints the
mark, planned ladder and current position without mutating state. The maker and
taker users need spot USDT; the lab's users 1 and 2 do.

Sharded D21 router: one process consumes each engine stream once and posts into
every configured cell.

```sh
cargo run --bin perp-ingestor -- \
  --cell 10=127.0.0.1:7200 \
  --cell 20=127.0.0.1:7210 \
  --ingest 1=127.0.0.1:21003=1=1
```

A one-cell deployment keeps `--ledger-addr` (or a single `--cell`) and is
routed through the same code path; same-cell fills stay one atomic page.

Collateral bridge: create a transfer, then run the worker. The escrow user is a
reserved spot user id (`u64::MAX` by default) and the asset id is the USDT
collateral asset.

```sh
cargo run --bin perp-bridge -- \
  --perp-addr 127.0.0.1:7200 \
  --spot-addr 127.0.0.1:7000 \
  --asset 2 \
  deposit --transfer-id 1 --user 7 --amount 100

cargo run --bin perp-bridge -- \
  --perp-addr 127.0.0.1:7200 \
  --spot-addr 127.0.0.1:7000 \
  --asset 2 \
  run

# or one reconciliation / a transfer status
cargo run --bin perp-bridge -- --asset 2 reconcile
cargo run --bin perp-bridge -- --asset 2 status --transfer-id 1
```

A deposit moves spot user -> external boundary -> spot escrow -> perp
collateral; a withdrawal reverses it. Spot duplicate external refs are treated
as already applied, and the durable perp-side stage makes a crash between any
two commands resumable. Reconciliation writes `bridge_backing:<asset>` and
logs stuck/failed transfers; an under-backed asset rejects new risk.

Demo instrument configuration and reads use `perp-cli`:

```sh
cargo run --bin perp-cli -- \
  --perp-addr 127.0.0.1:7200 \
  configure-instrument --instrument 1 --target 1 --symbol-id 1 \
  --base BTC --quote USDT --price-tick 0.01 --qty-step 0.0001

cargo run --bin perp-cli -- --perp-addr 127.0.0.1:7200 positions --user 1
cargo run --bin perp-cli -- --perp-addr 127.0.0.1:7200 account --user 1 --asset USDT
```

The full V1 MVP stack (spot ledger + perp ledger + engine + dispatcher +
ingestor + bridge + demo BFF) is one command from the repository root:

```sh
./scripts/demo-perp-mvp.sh
MVP_SMOKE=1 ./scripts/demo-perp-mvp.sh
```

See [`docs/perp/PERPETUAL_MVP.md`](../docs/perp/PERPETUAL_MVP.md).

The API is the gRPC `LedgerApi` (protobuf envelope, postcard payloads).
`GetUserState` returns one coherent per-user postcard view (account, positions,
conditionals, bridge transfers, mark and risk) for the BFF's 1 Hz poll; it holds
the state lock once and replaces five serial RPCs. The optional `Read` key
surface is JSON for operator/UI reads:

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
risk_orders:<instrument>:<limit>
backstop:<asset>
conditional:<order_id>
decision:<decision_id>
triggerable:<instrument>:<mark>:<limit>
triggerable:<instrument>:<mark>:<cursor>:<limit>
target:<target>
bindings:<after_seq>:<limit>
bindings_page:<after_seq>:<limit>
posting:<target>:<log_index>:<ordinal>
bridge:<transfer_id>
bridges:pending:<limit>
bridges:user:<user>:<limit>
bridges:<complete|failed|all>:<limit>
bridge_stats
bridge_liability:<asset>
bridge_backing:<asset>
outbox:<limit>
```

<a name="verify"></a>
## ✅ Verify

```sh
cargo test
cargo test --test perp_ha            # 3-voter leader kill + leader-aware client
cargo test --test perp_router_ha     # cross-cell router + perp-cell leader kill
cargo test --test status             # /health, /ready, /metrics and the SIGTERM drain
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
cargo bench --bench positions
PERP_SLO_CHECK=1 cargo bench --bench positions -- --check
```

The end-to-end tests cover two paths: the gRPC state-machine path (configure,
credit, place/bind, apply a fill, read both positions and the risk/funding
surface, chunked funding, snapshot/restart) and the full
dispatcher→engine→ingestor→position pipeline (`perp_pipeline.rs`), including
place→fill→position, amend→engine→ingestor→confirm, mark-triggered TP/SL
through the dispatcher and the close-only gate, and two targets on two
engines dispatched and ingested by one process with one engine batch per target.
`perp_router.rs` boots two perp cells, splits a cross-cell fill into one
posting per cell, checks duplicate-posting idempotency and proves an unbound
sequence moves every router cell close-only. `perp_router_ha.rs` makes the
taker cell a three-voter group, kills its elected leader after the taker binds,
and proves the router follows the new leader for two consecutive cross-cell
fills. `target_scale.rs` claims/binds
1,000 targets and advances 1,000 per-target cursors. Unit tests cover the
margin lifecycle (open, partial close, flip, liquidation price), amend
reserve/confirm/reject and event binding, conditional trigger/cancel/stale-mark/
stale-position/duplicate-decision behavior, funding chunk
idempotence/conservation, liquidation-index ordering, deterministic replay
hashing and lease renew/expiry/target-filter behavior.

`cargo bench --bench positions` builds 1,000,000 canonical positions and reports
the derived-index restore, canonical state hash, bounded/wide liquidation
queries, a 10,000-position funding chunk, fill apply p50/p99 and a 100,000-position
mass-crash drill. On the development host the fill apply path measured p50
~0.75 µs / p99 ~1.6 µs; the mixed 100k drill accepted 50,000 auction decisions
plus 50,000 engine ADL decisions in ~0.24-0.29 s (p99 ~12-18 µs) and the all-long drill
accepted 100,000 decisions (no ADL counterparties) in ~0.25 s (p99 ~6 µs). `PERP_SLO_CHECK=1 ... -- --check`
enforces the published p99 ≤ 50 µs and drain ≤ 2 s limits; override with
`PERP_SLO_DECISION_P99_US`/`PERP_SLO_DRAIN_MS`.

The 1,000-target debug test measured 9.4 ms setup, 0.9 ms claim+bind, 1.0 ms
per-target cursor fan-out and 32 ms state-hash+reload on the development host.
At 1M positions the per-user `positions_view` measured ~2 µs,
`user_state_view` sub-3 µs warm and 100 sequential user-state polls ~70-90 µs,
i.e. well under 1% of a one-second apply window; the per-user conditional/transfer
indexes keep those reads O(rows), not O(cell).

## 🧭 Next slices (priority order)

The next product build priority is **options** ([survey](../docs/options/OPTIONS_SYSTEM_SURVEY.md)); the
perp-specific slices below continue alongside it.

1. **#46g product depth** — user-range shard routing (D11), per-cell read budgets, the
   portfolio-margin gap (D19) and compliance. The leader-aware client, three-voter leader-kill drill,
   cross-cell router leader-kill drill and liquidator decision/notional budgets are landed;
   conditional entry/TP-SL, risk panels and public risk fields are landed.
2. **Cross-margin/portfolio shortfall**, dynamic premium/interest curves and insurance/socialized-loss
   governance remain later policy slices.
