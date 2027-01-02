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

**Status:** V1 is complete and lab-exercised — the position/margin core, the dispatcher/ingestor
with leases, per-target coalescing, multi-target ingest, amend and the D21 sequence→cell router,
the collateral bridge, the live index/mark service and trigger worker, funding,
liquidation/insurance/ADL, engine-order ADL, the backstop auction, the 100k drill and the published
latency SLO. The operations path serves `/health`, `/ready`, `/metrics` and a read-only `/console/`,
with HTTP probes, scrape annotations, a console Service/Ingress and SIGTERM drain for every perp
binary. Router/ingestor scale is complete, including the per-cell read admission budget
(`--max-inflight-reads`, `--max-inflight-read-units`, `--read-units-per-sec`) and bounded read
pages; the next work is user-range routing and D19 portfolio-margin exploration. The signed-off V1
product contract is [`docs/perp/PERPETUAL_V1_CONTRACT.md`](../docs/perp/PERPETUAL_V1_CONTRACT.md)
(`perp-v1.0`, decisions D1–D21 and API scope) with the published
[`docs/perp/PERPETUAL_CAPACITY_BUDGET.md`](../docs/perp/PERPETUAL_CAPACITY_BUDGET.md). The #43
ledger scale/storage design is shared with the spot ledger (same store/cell/migration contract;
separate Raft group, wire/snapshot version and release train) and its implementation is deferred:
[`docs/LEDGER_SCALE_DESIGN.md`](../docs/LEDGER_SCALE_DESIGN.md). The options service runs on the
same platform with its own ledger (see the
[options survey](../docs/options/OPTIONS_SYSTEM_SURVEY.md)); perp work continues alongside.

[![Perpetual architecture with HA design highlighted](../docs/perp/perp-ha.png)](../docs/perp/perp-ha.html)

*Interactive [architecture diagram](../docs/perp/perp-ha.html) — HA modes are shown on each component.*

## 🗺️ Service map

The service is one product on the shared Raft platform:

| Piece | What it does | Where |
|---|---|---|
| **Perp ledger** | Raft state machine: instruments, USDT collateral/holds, positions, isolated margin, funding, insurance, conditionals, liquidation/ADL, bridge transfers and bindings | this README |
| **`perp-dispatcher`** | Sole engine writer. Claims pending submit/cancel/amend records under a replicated lease, groups by engine target and coalesces one engine `Batch` + one ledger `Batch` | this README · [run](#run) |
| **`perp-ingestor`** | Ordered fill/lifecycle ingestion; `PerpIngestorSet` covers many targets and the D21 `PerpRouter` splits cross-cell fills into idempotent postings | this README · [run](#run) |
| **`perp-mark`** | Multi-venue index/mark, NATS publisher, optional checkpoint and live TP/SL trigger worker | this README · [mark price](../docs/perp/MARK_PRICE.md) |
| **`perp-funding`** | Funding-rate producer and chunked sweep driver | this README · [liquidation and funding](../docs/perp/LIQUIDATION_AND_FUNDING.md) |
| **`perp-liquidator`** | Liquidation auction proposer with exact per-instrument/cell/notional budgets | this README · [liquidation and funding](../docs/perp/LIQUIDATION_AND_FUNDING.md) |
| **`perp-bridge`** | Spot escrow ↔ perp collateral worker with reconciliation and the `bridge_not_backed` gate | this README · [perpetual MVP](../docs/perp/PERPETUAL_MVP.md) |
| **`perp-projector`** | Async PostgreSQL history projector (`perp_*` tables: orders, fills, transfers) for BFF `/fapi/v1/{allOrders,userTrades,income}` | this README · [`migrations/`](./migrations) |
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
- **TP/SL:** mark-triggered conditional orders (limit or market-at-trigger; a market
  conditional stores a positive reference price for its hold while the engine order has no price)
  with bounded, idempotent decisions carrying
  `mark_epoch`/`mark`/`position_seq`.
- **Bridge:** spot user → escrow → perp collateral (deposit) and the reverse (withdraw), every leg
  idempotent and crash-resumable.

## 🗄️ PostgreSQL history projection

`perp-projector` tails the additive `ProjectionFeed` RPC and writes committed order/fill/transfer
history into its own `perp_*` tables (`perp_ledger_journal`, `perp_ledger_entries`,
`perp_projector_checkpoint`, `perp_order_history`, `perp_fills`, `perp_transfers`) with the same
transactional checkpoint/idempotency contract as the spot projector. History is append-only: a
snapshot resync upserts retained orders/transfers without deleting fills. Resync reassembles
4 MiB `ProjectionSnapshot` chunks backed by an encoded-snapshot cache. Feed pages are accumulated
into a bounded commit batch (`--commit-max-entries` 1024, `--commit-max-bytes` 4 MiB,
`--commit-max-age-ms` 1000); repeated order/fill/transfer keys collapse to their final value and
sequence, and each table lane is written with one `jsonb_populate_recordset` statement per
500-row chunk inside the checkpoint transaction. The per-key `perp_fills_user_order_idx` migration
bounds per-order fill lookups, and `perp_0003_backfill_zero_timestamps.sql` plus the projector
fallback replace zero order/fill timestamps with journal commit/projection time. Run it with
`PROJECTOR_DATABASE_URL`/`--database-url` and `--ledger-addr`; the BFF uses the resulting
tables when `PROJECTION_DATABASE_URL` is set. Journal rebuild, lag metrics, reconciliation and
backup/failover remain TODO #38b–#38e/#39c.

## ♾️ The perp ledger

- **Raft/WAL/snapshot:** the optimized `matchengine-raft` `LogStore` plus a
  perp state machine with its own snapshot schema (`MRPPSNAP`, v9), CRC,
  atomic temp-file rename and directory fsync. Snapshots use the log-count
  policy plus a periodic timer (`--snapshot-interval-ms`, default 30 min, 0
  disables; it skips a node with no newly applied entries), and each voter
  accepts a configurable received-snapshot cap (`--max-snapshot-bytes`,
  default 256 MiB). Snapshot capture takes a copy-on-write reference under the
  apply lock and encodes it on a blocking task; an apply overlapping the
  in-flight encode pays the copy-on-write expansion. At 1M positions the bench
  measures ~190 ms canonical encode and a 49.6 MiB body. Terminal orders,
  conditionals and bridge transfers are capped at 100,000 each; `seen_fills` is
  a 262,144-event ring plus a cursor skip, and pending outbox records are
  indexed per target for claims.
- **Wire schema v8 / snapshot v9:** versioned postcard commands/responses. It is
  not the spot ledger's schema, and the perp and spot services roll independently.
  `StartLiquidationAuction` is an appended command variant, so existing log entry
  indices stay stable; snapshot v9 preserves the v8 body and adds the durable
  `order_id -> clientOrderId` mapping. Snapshot v8 keeps the v7 body and applies the engine-order
  ADL/backstop auction semantics. v8/v7/v6 snapshots load; older snapshots are rejected.
  A v9 snapshot is not readable by older voters, so upgrade every perp voter together
  or stop the group.
- **Instruments:** `InstrumentSpec` with price/qty ticks, leverage/margin tiers,
  funding parameters, fees, position/order caps, price band and insurance pool.
- **Collateral:** perp available/held USDT buckets and holds.
- **Collateral bridge:** `CreditCollateral` / `DebitCollateral` are idempotent
  by `transfer_id`, and the durable `BridgeTransfer` table tracks each stage.
  `perp-bridge` moves a spot user's USDT to a reserved spot escrow user and
  then credits perp collateral (deposit), or debits perp collateral and pays
  the spot user from escrow (withdraw). The spot leg uses
  [`BridgeWithdraw` and `Deposit`](../ledger/README.md#-compatibility) with
  high-bit external refs (`BRIDGE_REF_NAMESPACE`). A worker crash/restart resumes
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
- **Position/risk core:** per-position isolated margin, entry and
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
- **Funding producer:** `perp-funding` computes
  `clamp(venue_rate + interest, ±cap) * interval / 8h`, the next cumulative
  price-weighted index and drives `BeginFundingSweep`/`SettleFundingChunk`/
  `EndFundingSweep`. A restart resumes from `last_chunk + 1`; a payer is capped
  at margin and the funding-account shortfall is covered by the insurance/ADL
  waterfall at `EndFundingSweep`.
- **Liquidation/insurance/ADL:** `StartLiquidationAuction` (used by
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
  still waits for the bind grace and then closes the target. Event ingestion
  resolves a sequence through the current sequence map first and then through
  the retained replicated `RouterBinding` log, so a fill ordered before an
  amend (or before an early cancel response) still applies after the
  dispatcher has bound the new engine sequence or terminated the order: an
  amended order's old sequence keeps its binding, and a late fill on a
  terminal order settles volume/position without reopening it (becoming
  `filled` if it completes the order). That late-fill rule includes reduce-only
  orders: the live-order position guard no longer blocks settlement once the
  ledger order is terminal, so cancelling the stale order and replaying the
  page reconciles the engine's matched fill. Rebinding an unchanged order/sequence
  does not append a duplicate binding, keeping the 1,000,000-entry log
  comfortably above the default 262,144-event engine retention window. This
  prevents a cancel from an order the ledger never tracked (for example during
  a roll) from permanently closing the market.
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
  index (O(1), rebuilt on load), and a fill on a live reduce-only order that
  would flip its position is rejected before the order is mutated; the runtime
  active-liquidation index keeps a mass-crash
  scan O(1) per decision. The `conditional`, `conditionals`, `triggerable` and
  `decision` JSON reads render 128-bit ids as strings, so BFF-generated ids
  never overflow serde_json.
- **D21 router (v5):** every bind records `(target, engine_sequence, cell)` in
  an append-only binding log. `PerpRouter` consumes each engine stream once,
  resolves sequences through every cell's binding log, applies same-cell pages
  atomically through `ApplyPerpEvents` and splits cross-cell fills into two
  idempotent `ApplyPerpPostings` (taker/maker role, own fee). Each page advances
  a page-aligned cursor on every owning cell. A router page batch stops at its
  first rejected command: later commands in that batch are rejected without
  execution, including the trailing empty cursor command, so the cell cursor
  stays at the last successfully applied event until the page is replayed. A
  sequence unbound past the grace
  window, a rejected page or an expired cursor moves the target close-only on
  every cell. A restart resumes from the minimum cell cursor and skips cells
  that already applied the page; a restarted worker that sees the replicated
  close-only gate stays halted until an operator clears it after
  reconciliation.
- **Read surface and per-cell read budget:** account, order, position(s),
  positions for a user, instrument, mark, risk (with optional mark), instrument
  risk (mark/funding/insurance/open interest/position count), liquidation
  candidates, conditional order, decision (JSON-safe ids), triggerable page
  (JSON-safe ids), target status, router bindings and `bindings_page` (retained
  page plus watermark), posting idempotency, bridge transfer, pending
  transfers, bridge stats, bridge liability/backing, funding, funding sweep,
  insurance, pending outbox and stats through `LedgerApi.Read`. Every read RPC
  acquires a per-cell read permit charged by its bounded page (`1 + ceil(limit
  / 64)` units; point reads cost 1): the cell caps concurrent requests
  (`--max-inflight-reads`, default 256), weighted in-flight units
  (`--max-inflight-read-units`, default 4096) and units per one-second window
  (`--read-units-per-sec`, default 100000; each 0 disables that check). Excess
  reads fail with `RESOURCE_EXHAUSTED`, a `retry-after-ms` hint and no state
  lock wait; the BFF maps that to HTTP `429 perp_read_budget`. Pages use
  derived indexes: `bindings_page` binary-seeks the retained binding log,
  `triggerable` falls back to a lazy bounded page when a mark crosses more
  than the scan allowance, bridge complete/failed/all pages merge their
  creation-ordered indexes, and console position/order pages read the
  `(user, instrument)` and `(created_seq, order_id)` indexes. Counters are on
  `/metrics` (`perp_read_budget_*`) and `/console/api/summary`.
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
  RPC falls back to the fixed poll. After claiming, it reads every order view
  in one `GetOrders` RPC and caches immutable instrument→target mappings,
  resolving only unseen instruments concurrently; a warm batch therefore
  issues one batched read before the engine batch instead of one
  `GetOrder`/instrument pair per record. An accepted amend leaves confirmation to
  the ingestor so a fill that precedes the `Amended` event still applies the
  old terms. The lease is renewed by its owner and reclaimable after expiry, so
  dispatcher replicas cannot both own a record before a leader change/restart.
  The deterministic `perp-intent:<id>`/`perp-cancel:<id>:<seq>` keys make a
  retry safe. `CancelPerpIntent` supersedes a pending amend: when the dispatcher
  already acknowledged the engine amend (`amend` outbox `Done`) it keeps the
  pending terms until the ingestor consumes the ordered `Amended` event, and
  the cancel request carries `pending_amend.new_price` with the bound new
  sequence; otherwise it retires the amend and releases its reserved hold
  delta before queueing the cancel. A cancel therefore never dead-ends on
  `amend_pending`, and a fill ordered before the amend still sees the old terms
  and volume. The retained router binding is readable as `Read` key
  `binding:<target>:<sequence>` (including after a terminal order leaves the
  live sequence map), which the BFF private stream uses to normalize desk
  `ORDER_TRADE_UPDATE` frames. Optional `--status-addr` serves `/health`,
  `/ready` and Prometheus `/metrics` (`perp_dispatcher_*`, including
  `rejected_total`, `rejected_unexpected_total`, and dedicated
  `rejected_amend_would_cross_total`/`rejected_post_only_would_cross_total`
  counters). Expected `AmendWouldCross`/`PostOnlyWouldCross` rejections log at
  INFO; every other engine rejection stays at WARN.
- **Ingestor:** `perp-ingestor` consumes the engine event log through the gRPC
  `MatchEngineApi.Events` RPC, converts `MatchEvent` pages to `ApplyPerpEvents`
  and persists the cursor. Its event client follows `leader-addr` redirect
  metadata when engine leadership moves and reconnects from the configured
  seed address after transport failures, so a long-lived channel cannot stay
  pinned to a stale leader. It confirms a pending amend when the replicated
  `Amended` event matches, and binds a re-priced order under its new sequence.
  `PerpIngestorSet` runs many per-target ingestors in one process with a
  bounded poll fan-out; the binary takes repeated
  `--ingest target=engine_addr=engine_id=instrument` mappings. It retries an
  unbound sequence within a bind grace. With repeated
  `--cell cell=ledger_addr` mappings the same binary runs the D21
  `PerpRouter`/`RouterSet` instead of a single-cell ingestor.
- **Ingestor/router scale:** `PerpIngestorSet` and `RouterSet` run one
  tick loop per target behind a shared `--max-inflight` permit budget, so one
  target waiting out its 5 s unbound grace does not hold back another target. A routed page honors
  `--page-limit` up to 1,000, applies
  independent cells with bounded `--cell-concurrency` (default 16), and reads
  `bindings_page:<after_seq>:<limit>` so each refresh carries the replicated
  binding watermark. Local sequence→cell entries at or below that watermark are
  pruned in append order, not by scanning the whole map. `ApplyPerpEvents` carries
  an `Arc<Vec<PerpEvent>>` and the single-cell ingestor builds one command per
  page, so unbound retries reuse the page; the postcard field shape is unchanged
  and a compatibility test pins it. The 100-target × 500-event routing fixture
  measures sub-millisecond p99 (about **0.3–0.4 ms**) at both 1 and 10 cells
  (`ten_cells_hundred_targets_keep_page_routing_flat`); the slot scheduler test
  proves a 250 ms stalled target does not delay later targets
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
[docs/RUNBOOK.md](../docs/RUNBOOK.md#spot-perpetual-and-options-simulators).

Perp ledger:

```sh
cargo run --bin perp-ledger -- \
  --id 1 \
  --api-addr 127.0.0.1:7200 \
  --raft-addr 127.0.0.1:7201 \
  --status-addr 127.0.0.1:7202 \
  --data-dir /tmp/matchengine-perp-ledger \
  --max-inflight-reads 256 \
  --max-inflight-read-units 4096 \
  --read-units-per-sec 100000 \
  --init
```

A follower redirect derives the leader API port as `raft_port - --api-port-offset`;
the offset defaults to the local `raft_port - api_port` (1 for Kubernetes Raft 7201 → API 7200,
100 for a same-host Raft 7200/API 7100 layout). Explicit `0` keeps the uniform API-port fallback.
The three read-budget flags also read `PERP_MAX_INFLIGHT_READS`,
`PERP_MAX_INFLIGHT_READ_UNITS` and `PERP_READ_UNITS_PER_SEC`; the control plane renders them from
`PerpLedgerService.spec.readBudget`. Setting any limit to `0` disables that rejection check while
keeping its counters.

### Status, metrics and shutdown

`--status-addr` (env `PERP_STATUS_ADDR`) serves the internal HTTP status listener:

| Path | Meaning |
|---|---|
| `/health` | 200 while the Raft core is running; 503 after it stops. Liveness probe. |
| `/ready` | 200 only with a running core, a known leader and an applied state machine; 503 on a leaderless or stopped node. Readiness probe. |
| `/metrics` | Prometheus text: Raft term/log/applied/snapshot/leader/voters, quorum-ack and leader-contact age, state `seq`, accounts/holds/instruments/positions/orders/conditionals/decisions/bindings, pending outbox/leases, funding sweeps, insurance pools, liquidations, bridge pending/complete/failed, submit/await-pending counters and the per-cell read-budget limit/in-flight/peak/window/admitted/rejected counters (`perp_read_budget_*`). |
| `/console/` | Read-only embedded perp console (shared `ledger/web/console-lite` assets): node/cluster state, accounts, positions, orders, instruments, outbox/leases, bridge, funding/insurance/liquidation counters and per-key lookup. |
| `/console/api/summary`, `/console/api/lookup` | JSON pages behind the console; large `u128` order/hold/transfer IDs are serialized as strings. |

The listener is read-only and internal-only; it has no console command or write endpoint, so the
spot ledger's guarded leadership/snapshot/purge actions are not reachable from it. The renderer
always adds a pod-0-pinned `<name>-console` Service; `spec.consoleHost` on a `PerpLedgerService`
adds an Ingress, and the manager's **perpetual** view links to `http://<consoleHost>/console/`. The Kubernetes renderer adds the status port, HTTP
startup/readiness/liveness probes and the `prometheus.io` scrape annotations to the
`PerpLedgerService` StatefulSet, and the operator/NetworkPolicy admits the observability namespace
to it. All perp binaries drain on SIGTERM as well as SIGINT, so a pod roll exits promptly instead
of waiting out `terminationGracePeriodSeconds`; the ledger stops the status listener, aborts the
snapshot timer and shuts Raft down before exiting.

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

`perp-cli` exposes `funding`, `funding-settle`, `liquidations`,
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
  --cell 0 \
  --status-addr 127.0.0.1:7202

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
the state lock once and replaces five serial RPCs. `WaitOrders` blocks on the applied-sequence watch for per-order submit/cancel/amend predicates
(with an optional `min_seq` barrier and per-item wait capped at 5 s) and returns a coherent view
page. `GetOrders` batches up to
4096 order ids under one state lock for the dispatcher and BFF batch waits
(additive RPC over existing postcard view types; wire v8/snapshot v9 unchanged,
with bounded-concurrency single-read fallback on older voters). The optional
`Read` key surface is JSON for operator/UI reads:

```text
stats
instrument:<id>
position:<user>:<instrument>
positions:<user>
account:<user>:<asset>
hold:<hold_id>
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
cargo test --test status             # /health, /ready, /metrics, /console, read budget and SIGTERM drain
cargo clippy --all-targets -- -D warnings
cargo fmt --all -- --check
cargo bench --bench read_budget      # per-cell read admission overhead
cargo bench --bench positions
PERP_SLO_CHECK=1 cargo bench --bench positions -- --check
```

The gRPC API uses zero-copy `Bytes` protobuf envelopes and a bounded pooled postcard buffer path
through `matchengine-ledger-kit` (wire v8/snapshot v9 unchanged); `RAFT_CORE_WORKERS` optionally
runs OpenRaft on a dedicated runtime (unset/`0` keeps the shared runtime). The #41c measurements
are in [`docs/PERFORMANCE.md`](../docs/PERFORMANCE.md#ledger-zero-copy-codec-buffer-pool-and-dedicated-runtime-41c-2026-12-22).

The end-to-end tests cover two paths: the gRPC state-machine path (configure,
credit, place/bind, apply a fill, read both positions and the risk/funding
surface, chunked funding, snapshot/restart) and the full
dispatcher→engine→ingestor→position pipeline (`perp_pipeline.rs`), including
place→fill→position, amend→engine→ingestor→confirm, mark-triggered TP/SL
through the dispatcher and the close-only gate, and two targets on two
engines dispatched and ingested by one process with one engine batch per target.
`tests/status.rs` also proves the per-cell read budget admits point reads,
rejects an over-budget page with `RESOURCE_EXHAUSTED` + `retry-after-ms`, and
reports limits/admitted/rejected on `/metrics` and the console summary.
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

## 🧭 Next work (priority order)

The options V1 surface is complete
([design](../docs/options/OPTIONS_SYSTEM_DESIGN.md)); the perp-specific work below continues
alongside it. The `#46a` design gate is signed off in
[`perp-v1.0`](../docs/perp/PERPETUAL_V1_CONTRACT.md) with the published
[capacity budget](../docs/perp/PERPETUAL_CAPACITY_BUDGET.md); D19, D15 and the deferred `#43e`
user-range migration remain out of V1.

1. **#46g product depth** — the P2 residual is complete: per-cell read admission/weighted read
   budgets, bounded/indexed read pages, `perp_read_budget_*` metrics and the `PerpLedgerService`
   `readBudget` renderer fields join the leader-aware client, three-voter leader-kill drill,
   cross-cell router leader-kill drill, liquidator decision/notional budgets, conditional
   entry/TP-SL, risk panels and public risk fields. Remaining program items are user-range shard
   routing (D11, deferred with #43e), the P3 portfolio-margin gap (D19) and postponed compliance.
2. **Cross-margin/portfolio shortfall**, dynamic premium/interest curves and insurance/socialized-loss
   governance remain later policy work.
