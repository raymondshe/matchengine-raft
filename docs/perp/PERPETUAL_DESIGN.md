# Perpetual trading and position management — design proposal

> **Status (2026-12-16): design record with the V1 implementation landed.** The perp ledger and
> its vertical slices are implemented in [`perp_ledger/`](../../perp_ledger/README.md): wire **v8**
> / snapshot **v9** (v8/v7/v6 snapshots load), instruments, USDT collateral and holds, intents/outbox
> with replicated claim/lease, `perp-dispatcher` (sole engine writer) and `perp-ingestor`/D21
> router, isolated position/margin/PnL core, mark checkpoints and the live `perp-mark` trigger
> worker, funding sweeps and producer, liquidation/insurance/ADL with engine-order ADL and the
> bankruptcy-price backstop auction, collateral bridge (`perp-bridge`), read budget/paged reads,
> `PerpLedgerService` control plane, status/metrics/console and the 100k drill/SLO. The order BFF
> carries spot/perp/options targets in one process; the full V1 stack is
> [`scripts/demo-perp-mvp.sh`](../../scripts/demo-perp-mvp.sh) / `demo-local-mvp.sh` and
> [`PERPETUAL_MVP.md`](./PERPETUAL_MVP.md). **Signed-off V1 product contract:**
> [`PERPETUAL_V1_CONTRACT.md`](./PERPETUAL_V1_CONTRACT.md) (`perp-v1.0`, 2026-12-22) and the
> published [`PERPETUAL_CAPACITY_BUDGET.md`](./PERPETUAL_CAPACITY_BUDGET.md). **Current
> implementation contract is owned by [`perp_ledger/README.md`](../../perp_ledger/README.md),
> [`docs/perp/README.md`](./README.md) and [`AGENTS.md`](../../AGENTS.md)**; this document keeps
> the decisions, equations and risk/mark contracts. Remaining: cross-product portfolio margin
> (D19, deferred), user-range cell migration/routing implementation (deferred with #43e), deeper
> multi-host/no-fsync evidence (#10), external-oracle evidence (#46c lab-limited) and
> compliance/user-management work (D15 postponed).

**Date:** 2026-12-05 (position/margin core updated 2026-12-06; condensed 2026-12-16)

**Scope:** a perpetual-futures layer on the existing match engine, spot ledger, BFF, market-data and
control-plane stack, with an in-memory perp ledger for positions, margin and risk.

**Related:** [`FEE_DEDUCTION.md`](../spot/FEE_DEDUCTION.md),
[`IN_MEMORY_ASSET_MANAGEMENT.md`](../spot/IN_MEMORY_ASSET_MANAGEMENT.md),
[`LEDGER_SCALING.md`](../LEDGER_SCALING.md), [`LEDGER_SCALE_DESIGN.md`](../LEDGER_SCALE_DESIGN.md),
[`ORDER_TYPES_V11.md`](../ORDER_TYPES_V11.md), [`MATCH_RESULTS.md`](../MATCH_RESULTS.md),
[`VOTER_SIZING.md`](../VOTER_SIZING.md), [`PERPETUAL_SCALE_AUDIT.md`](./PERPETUAL_SCALE_AUDIT.md),
[`PERPETUAL_INDUSTRY_NOTES.md`](./PERPETUAL_INDUSTRY_NOTES.md),
[`MARK_PRICE.md`](./MARK_PRICE.md), [`LIQUIDATION_AND_FUNDING.md`](./LIQUIDATION_AND_FUNDING.md).

## 1. Executive summary and architecture

The matching engine remains the matcher. A **separate perp ledger Raft group** owns perp collateral,
positions, orders/outbox, funding, insurance and risk; the spot ledger remains spot/custody and only
moves USDT through a small idempotent bridge. A position-only service over spot collateral was
rejected because it would need a cross-group handoff on every fill. The design target is O(1)
in-memory position updates, 100k fills/s per cell, amortized p99 apply < 10 µs/fill (entry-level p99
at the chosen page size) and 1M open positions — hypotheses to validate via the scale audit and
benches.

```text
BFF / gateway
  ├── spot routes ─────────────► spot ledger (unchanged)
  ├── perp routes ─────────────► perp ledger Raft group
  └── collateral transfer ─────► perp-bridge (spot escrow ⇄ perp account)

Perp ledger (one cell, 3 or 5 voters)
  ├── accounts/holds + positions/margin/PnL/funding/risk index
  ├── instruments/targets + orders/outbox + mark checkpoint
  └── outbox ─► perp-dispatcher ─► match engine (one symbol)
                              fills/lifecycle ─► perp-ingestor / D21 router ─► ApplyPerpEvents/Postings

perp-mark (off-ledger index/mark + trigger) ── live mark ──► risk/liquidation worker + market data
perp-funding ── price-weighted index + chunked sweeps ──► perp ledger
perp-liquidator ── StartLiquidationAuction(mark, position_seq) ──► perp ledger
bridge: spot user ─► spot escrow ─► perp credit; reverse for withdraw
```

## 2. Decided architecture records

- **D1 (decided 2026-12-05): separate perp ledger + bridge.** It owns perp collateral, positions,
  orders/outbox, funding and insurance; the spot ledger is untouched and exposes an escrow account/
  transfer primitive. The bridge with idempotent transfer IDs/reconciliation was required before
  launch and is implemented. Cross-product/unified margin is out of v1; if a single spot+perp margin
  account becomes a near-term hard requirement, revisit D1 and D19. **D1 is closed for v1; only D19
  can reopen it.**
- **D11 (decided 2026-12-05): user-range sharding** aligned with spot/order-system shards; engine
  stays per symbol. A user's perp accounts/positions/orders/margin/risk stay in one cell;
  cross-symbol fills inside a cell are atomic, cross-cell fills use two idempotent postings and a
  clearing account. One cell until measured apply rate/memory/snapshot requires sharding.
- **D2 (decided 2026-12-06): isolated margin v1**; cross/portfolio margin is a later phase tracked
  with D19.
- **D18 (decided 2026-12-06): idempotent `perp-bridge` worker + durable transfer table in the perp
  ledger**; spot escrow is a reserved spot user using existing `Deposit`/`Withdraw`; reconciliation
  gates new risk; no per-fill handoff.
- **D21 (decided 2026-12-06): one cell v1 with multi-target coalescing ingestor; when sharded, a
  dispatcher sequence→cell map routes each stream once and cross-cell fills use two idempotent
  postings + clearing with a completeness/close-only contract** (implemented: binding log,
  `ApplyPerpPostings`, target close-only); engine tag rejected for v1.

## 3. Recommended v1 scope (implemented unless marked deferred)

| Dimension | v1 shape |
|---|---|
| Contract | Linear, USDT-margined perpetual, base quantity, no contract multiplier, settlement=quote=USDT. Deferred: inverse/coin-margined, quanto, futures/options, multiplier |
| Margin | Isolated per position; perp initial margin held in perp ledger. Deferred: cross/portfolio (D19) |
| Position mode | One-way net position per user/instrument. Deferred: hedge mode |
| Collateral | USDT only; separate spot/perp accounts moved by bridge. Deferred: USDC/multi-collateral/unified margin |
| Leverage | Tiered/configurable; code uses per-instrument tiers and an integer leverage in intents; demo max 20 / contract policy caps. Business cap/schedule via D9/D14 |
| Funding | 8h default, 1/2/4h configurable with `8/N` normalization; clamped rate, cumulative funding index, explicit notional basis (`Mark` or `Index`, never mixed) |
| Liquidation | Mark-triggered, partial-first then full, IOC/market reduce-only auction at bankruptcy price, engine-order ADL + backstop + insurance pool; margin clawback and pro-rata socialized loss fallback. Deferred: cross margin/dynamic curves |
| Order types | Existing engine limit/market/IOC/FOK/GTD/Day/post-only/stop/trailing/peg/STP where applicable plus ledger reduce-only; perp intents currently limit/market base-volume, reduce-only; stops/quote-volume/iceberg rejected on the perp intent path |
| Oracle/mark | Independent sources, three-reference median (basis EMA, funding-time basis, contract ref), staleness/deviation/quorum guards; normal orders/fills carry no mark; risk/trigger decisions carry the mark/epoch; optional coarse checkpoint; price bands. MVP D6 also records Binance-index source choice |
| Deployment | Separate perp ledger + bridge + workers; `PerpLedgerService` control plane; spot ledger unchanged |

Competitive context (Binance/OKX/Bybit/Deribit/Hyperliquid/dYdX): composite mark with bounded basis
and deviation/staleness guard used for PnL/liquidation; clamped interval-normalized funding;
incremental liquidation at bankruptcy price → grouped insurance → ADL/socialized-loss fallback;
notional risk tiers/position caps/price bands with fill-time recheck; cross/portfolio margin is the
main competitive gap (D19). See [`PERPETUAL_INDUSTRY_NOTES.md`](./PERPETUAL_INDUSTRY_NOTES.md).

## 4. Domain model and core equations

- **InstrumentSpec** (replicated in perp ledger/control plane; engine keeps its symbol/precision
  config): instrument id/kind (`LinearPerpetual`), base/quote/settlement assets, contract
  multiplier (1 for base-quantity linear v1), price tick/qty step, max leverage, notional margin
  tiers (`max_notional`, `max_leverage`, maintenance-margin rate), funding interval/notional basis/
  cap/interest, fee rates, liquidation fee, max position/order, price band, grouped insurance pool
  id, oracle spec (sources, max age/deviation, basis half-life). A tier is selected by position
  notional at mark; worst-case tier prices a new order.
- **Position:** user, instrument, signed size (positive long/negative short), average entry price,
  isolated margin, cumulative realized PnL, last funding index, liquidation price, state
  (`Open`/`Liquidating`/`Closed`), opened/updated sequences. Perp ledger has its own accounts with
  available/held buckets; isolated margin is a hold; fills move holds↔margin and settle PnL/fees in
  the perp ledger; spot only holds aggregate escrow backing.
- **Equations (`Fixed` 18-scale, checked i128; overflow rejected, never wrapped):**
  - `N = mark × q`; unrealized PnL long `(mark − P) × q`, short `(P − mark) × q`.
  - Equity `E = M + unrealized_pnl − F` (fees already debited); maintenance `MM = mark × q × mmr`;
    health `E / MM` (or `E − MM`); liquidate when `health <= 1`.
  - Initial margin for new/increased position `IM = notional / leverage` + fee buffer, rounded up
    (code uses worst-case tier/leverage and policy floors); margin/freezes round up, realized PnL/
    funding exact signed.
  - Funding: price-weighted cumulative index `I` in quote per base (`I_t = Σ mark_s × rate_s`);
    `funding = q × (I_now − I_entry)`, positive paid by longs to shorts. Each position records its
    last settled index; a position touched between intervals accrues without double charge.
  - Liquidation price (isolated, ignoring fee buffer): long `(P*q − M + F) / (q*(1−mmr))`; short
    `(M + P*q − F) / (q*(1+mmr))`.
  - Bankruptcy price: where `E = 0`; a liquidation fill worse than bankruptcy creates shortfall
    covered by insurance/ADL/clawback. Flip realizes closed quantity at fill price and opens residual
    at the same price; never carries old entry price to the new side.
- **Accounting counterparties:** per-instrument clearing/position-pool account (realized PnL), funding
  pool (zero-sum, rounding residue to insurance), fee account, grouped insurance fund, and spot
  escrow/backing account. Every perp position cash flow posts against one so each asset sums to
  zero. Chart decisions (per-instrument clearing, funding pool, grouped insurance, fee accounts, no
  off-ledger PnL) are D17/implemented; exact accounts/reads are in `perp_ledger/README.md`.

## 5. Mark, funding, liquidation and ordering contracts

### 5.1 Mark/funding/liquidation responsibilities

- **Index/mark service (`perp-mark`):** robust aggregate of independent venues, `median(P1,P2,P3)`
  with basis EMA, funding-time basis and contract reference, source quorum/outlier/staleness/
  deviation guards; publishes latest view on Core NATS `<prefix>.mark.<instrument>` and
  `/v1/mark/{instrument}`; optional coarse checkpoint/trigger worker. Live mark cadence ~1 s; source
  quorum and cross-venue policy live in [`MARK_PRICE.md`](./MARK_PRICE.md). The MVP D6 records the
  Binance-index source choice and freshness guard; the three-reference median implementation remains
  the production path for independent-oracle evidence. Deferred: licensed/multi-site sources,
  source-failover drills and scale comparisons.
- **Mark transport/WAL budget (D20):** mark is an **observation**, not a ledger transaction. Live
  mark stays off-ledger; normal placements and fills carry **no mark**; only risk/trigger decisions
  (`StartLiquidation`, `StartLiquidationAuction`, `TriggerPerpConditional`, ADL decisions) carry the
  `mark_epoch`/`mark` and `position_seq`/`order_seq` they used; funding carries its price-weighted
  index; an optional `SetMarkCheckpoint` (default coarse, about 60 s) supports read/restart and a
  backstop price-band sweep. There is no per-tick mark stream and no mark-vs-fill ordering claim; the
  ledger log orders commands (fills, decisions, funding, checkpoints). Original WAL budget: 0 mark
  bytes per normal placement/fill; rare decision + index + optional checkpoint (~86 MB/day/voter at
  1,000 instruments per 60 s checkpoint) versus ~5.2 GB/day for 1 s batched marks.
- **Store decisions, not observations:** observations (mark/index/BBO) are not in the perp log;
  decisions (liquidation, TP/SL trigger, ADL, funding settlement) are logged with deterministic
  `decision_id`, instrument/position/order id, position/order sequence, mark epoch/mark (or funding
  index), action, target volume/price, reason/evidence and execution/outbox linkage. `apply` applies
  the stored decision, never re-evaluates against a live mark; stale epoch/sequence is rejected and
  the worker re-reads; duplicate `decision_id` is idempotent; producer is single-writer/lease per
  shard; decision + outbox created in one apply so crash recovery is deterministic. Raw ticks live
  in market data/archive, not the ledger.
- **Conditional TP/SL:** engine stops trigger on last trade deterministically; mark-price TP/SL is a
  perp-layer decision: worker pages triggerable index and submits `TriggerPerpConditional` with
  mark epoch/mark/position_seq; ledger logs decision then places/cancels via outbox; never an
  untracked engine order; trigger source is explicit (current v1 refuses `TriggerSource::Last`).
- **Funding:** `perp-funding` computes `clamp(venue_rate + interest, ±cap) * interval / 8h`, next
  cumulative price-weighted index, drives `BeginFundingSweep`/`SettleFundingChunk`/`EndFundingSweep`
  with 10k-position default chunks (1M positions = 100 entries/epoch); restart resumes from
  `last_chunk+1`; payer is capped at margin and `EndFundingSweep` covers shortfall via insurance/ADL
  waterfall; idempotent by `(instrument, funding_epoch, chunk_id)`, zero-sum. A fill settles accrued
  funding before resizing. A 1M-position sweep drill and dynamic premium/interest curves remain open.
- **Liquidation worker (implemented #46f):** `perp-liquidator` is a proposer, not position owner:
  reads live mark + bounded risk page, dates checks (mark age/quorum/divergence, position seq),
  ranks candidates by health/ADL rank/age, respects per-instrument/per-cell/notional budgets, and
  submits `StartLiquidationAuction` with `decision_id`/`mark_epoch`/`position_seq` (deterministic
  from instrument/position sequence/action/epoch; duplicate ignored; stale rejected/re-read).
  Partial-first target restores health above maintenance+buffer, capped by depth/budget/price band/
  max order; ledger validates decision/mark/seq/band/health, caps IOC to position size minus
  working reduce-only volume, computes bankruptcy price, creates reduce-only IOC at mark band edge
  plus engine-order ADL counterparties at bankruptcy price (derived side/rank index) and insurance-
  vault backstop owned by `BACKSTOP_USER` for residual, all in outbox order before the IOC. Matched
  auction settles at current equity; unfilled auction falls back to grouped insurance pool → ADL
  margin clawback (profitable positions ranked by leveraged PnL) → pro-rata socialized loss.
  `perp-liquidator` sweeps unfilled auction orders after `--risk-order-ttl-ms` via `risk_orders`;
  simple `StartLiquidation` remains compatibility/test path. Worker is lease/single-writer per
  shard; mark staleness halts decisions; engine-unreachable decisions remain pending with bounded
  backoff; mass-crash circuit breakers/close-only and observability metrics are required. The 100k
  mass-crash drill and p99 ≤ 50 µs / drain ≤ 2 s SLO (`PERP_SLO_CHECK=1 cargo bench --bench
  positions -- --check`) are landed; live stale/worker-kill/liquidity/insurance-depletion drills and
  cross-margin/dynamic curves remain / are covered by tests where noted in
  [`LIQUIDATION_AND_FUNDING.md`](./LIQUIDATION_AND_FUNDING.md).

### 5.2 Order lifecycle and reduce-only

1. BFF validates ticket, reads instrument/mark/account risk (reads may use follower + `min_seq`;
   write goes to leader) and rejects stale/unhealthy mark, out-of-band price, tick/step errors
   before holds/engine writes.
2. `PlacePerpIntent` atomically selects worst-case margin tier at mark/order price, reserves initial
   margin + worst-case non-negative fee in perp account, records intent (leverage, reduce-only,
   engine order; one-way/net, no mark field) and appends submit outbox. BFF returns durable `202`
   with intent id/status URL by default (`--order-wait-ms 0`; positive waits for bind).
3. `perp-dispatcher` claims with replicated lease, writes normal engine `Place` with deterministic
   `perp-intent:<id>` key, binds/rejects in perp ledger; a cancel uses the pending amend's new terms
   when an amend is dispatched, and amends bind via the ingestor's `Amended` event so fills ordered
   before an amend settle old terms.
4. Engine fills stream through `perp-ingestor`/D21 router into ordered `ApplyPerpEvents`/
   `ApplyPerpPostings`: open/increase/reduce/close/flip, entry/PnL/fees/funding/margin, liquidation
   price/risk index, incremental OI/counts. Unbound sequence retries within bind grace then closes
   target; retained `RouterBinding` log resolves superseded amend/cancel sequences; late fills on
   terminal orders settle without reopening.
5. Cancel/amend/expiry release unfilled margin holds and reduce-only reservations; status is read
   from perp ledger, never inferred from engine state. The saga is inside the perp domain; spot is
   not on the fill path.

**Reduce-only (D10):** risk-layer reservation v1 — derived `(user, instrument, side)` open-volume
index reserves position size; a fill on a live order decrements/rechecks and rejects a flip guard
crossing; cancel/expiry releases; engine sees a normal reduce-only order. A late fill on an already
terminal order settles the engine match without reopening the order, including reduce-only orders,
so an operator can terminalize a stale order and replay the rejected router page. The live-order
guard still rejects an engine-side race that over-fills a resting reduce-only order; the 2027-01-02
router incident makes an engine-position-aware reduce-only guard a follow-up, while the current
path stays fail-closed and no longer advances the cursor past a rejected page.

## 6. Sharding, routing and bridge contracts

- **D11 user-range cells:** perp ledger scales by contiguous user IDs; one user's accounts/
  positions/orders/margin/risk stay in one cell. Same-cell cross-symbol fills atomic; cross-cell
  fills two idempotent postings with per-cell clearing and completeness/close-only contract. One
  cell until envelope triggers (TODO #43 revisit triggers); implementation deferred with #43e.
  Stored `user_id → cell` mapping (not pure hash); coordinate with spot/order-system shards.
- **D21 event routing:** one cell v1 uses multi-target coalescing ingestor (`PerpIngestorSet`).
  Sharded: every bind records `(target, engine_sequence, cell)` in append-only router binding log;
  `PerpRouter` consumes each engine stream once, resolves sequences across cells, applies same-cell
  pages atomically via `ApplyPerpEvents`, splits cross-cell fills into two idempotent
  `ApplyPerpPostings` (taker/maker role, own fee), advances page-aligned cursors on owning cells;
  unbound past grace/rejected page/expired cursor closes target on every cell; restart resumes from
  minimum cursor, skips already-applied cells; replicated close-only gate stays halted until operator
  clears after reconciliation. Binding log retained (1,000,000 entries above default event window),
  readable as `binding:<target>:<sequence>` even after terminal order; `bindings_page` carries the
  replicated watermark for pruning; rebinding same sequence does not append duplicate.
- **Bridge (D18):** `CreditCollateral`/`DebitCollateral` idempotent by `transfer_id`; durable
  `BridgeTransfer` table tracks stages; `perp-bridge` moves spot user USDT to reserved spot escrow
  user then credits perp (deposit) or debits perp and pays spot user from escrow (withdraw). Spot
  legs use existing `Deposit`/`Withdraw` with external refs namespaced under high bit
  (`BRIDGE_REF_NAMESPACE`), so spot wire/snapshot untouched. Every leg idempotent/crash-resumable;
  worker reconciles `spot_escrow` vs perp user liability; under-backed asset rejects new
  non-reduce-only risk with `bridge_not_backed` while cancels/reductions continue; pending/failed/
  stuck transfers exposed for alerts. `tests/perp_bridge.rs` covers round trip/crash/duplicates/gate.

## 7. Perp ledger design and current contract

### 7.1 State and capacity decisions

Perp ledger has its own `PerpTypeConfig`, state machine, wire and snapshot, starting from the spot
ledger patterns but with separate schemas/snapshots/release train. Key state (implemented details
in `perp_ledger/README.md`): perp accounts/holds, instruments/targets, positions keyed by user then
instrument, per-instrument ordered user set for funding/risk sweeps, incremental position counts/OI,
orders/user open-order index, conditional orders + per-instrument trigger index, bounded decision/
liquidation records and `client_keys` dedupe, `sequence_orders`/`RouterBinding` log, outbox with
per-target claimable index, per-instrument long/short liquidation ladder ordered by price,
resumable funding sweeps, mark checkpoint, insurance pools, clearing/fee/funding accounts, engine
cursors and target status gates. Positions are not a separate service (avoid cross-service handoff
on fill); spot ledger accounts/positions are untouched.

Capacity decisions: no full-state clone on batch apply (undo journal/in-place touch journal);
snapshot encoded outside lock; terminal/order/conditional/bridge retention caps (100,000 for
terminal orders/conditionals/bridge transfers with archive; `seen_fills` 262,144 ring plus cursor
skip); per-instrument indexes for O(liquidatable + log n) scans and per-target outbox pages for
1,000 targets; bounded decision records; 1M-position budget and memory/snapshot measurements in
`PERPETUAL_SCALE_AUDIT.md` and `PERFORMANCE.md`; snapshots use `--snapshot-logs` plus periodic timer
(default 30 min/0 off), `--max-snapshot-bytes` (default 256 MiB) per voter; configurable snapshot
budget/COW/incremental snapshots or ~100k-position user cells remain scale choices. A cell enforces
per-cell read admission budget (`--max-inflight-reads` default 256, `--max-inflight-read-units`
default 4096, `--read-units-per-sec` default 100000) charged by bounded page size, returning
`RESOURCE_EXHAUSTED`+retry hint (BFF maps 429 `perp_read_budget`); derived indexes back pages.

### 7.2 Commands/APIs/versions (current contract)

Current commands/reads/JSON keys are owned by `perp_ledger/README.md`; the design's contracts kept:
`ConfigureInstrument`, collateral `CreditCollateral`/`DebitCollateral`, intents
`PlacePerpIntent`/`CancelPerpIntent`/`AmendPerpIntent` + `BindPerpOrder`/`ConfirmAmend`/
`RejectAmend`/`AckAmendDispatch`/`RejectPerpOrder`/`CancelPerpOrder`/`ExpirePerpOrder`, conditional
`PlacePerpConditional`/`CancelPerpConditional`/`TriggerPerpConditional`, ingestion
`ApplyPerpEvents`/`ApplyPerpPostings`, target gate `SetTargetStatus`, bridge transfer commands,
mark `SetMarkCheckpoint`, funding `BeginFundingSweep`/`SettleFundingChunk`/`EndFundingSweep`,
liquidation `StartLiquidationAuction`/`FundInsurance` (plus compatibility `StartLiquidation`),
outbox `ClaimOutbox`/`Batch` and reads (accounts, positions pages, risk/instrument risk, mark,
funding/sweep/insurance, conditional/decision/triggerable, liquidations, bindings/posting, bridge,
target/outbox/lease stats, `GetUserState`, JSON `Read` keys). Only risk/trigger decisions carry
mark/epoch/position sequence; normal intents/fills carry none. Ledger clients are leader-aware
(`leader-addr` cache, member fallback, `min_seq`); the BFF uses `PerpLedgerClient`.

**Durability/versioning (current):** perp ledger has its own segmented WAL/snapshots/state hash,
own wire and snapshot release train. **Wire schema v8 / snapshot v9**: `StartLiquidationAuction`
and related variants are appended so existing log indices stay stable; snapshot v9 preserves the
v8 body and adds the durable `order_id -> clientOrderId` mapping; snapshot v8 keeps the v7 body
and applies engine-order ADL/backstop auction semantics; v8/v7/v6 snapshots load, v6 load prunes
terminal history, and older snapshots are rejected. v7 added terminal/conditional/bridge retention
and watermark; v8/v9 are not readable by older voters, and a consensus-affecting change requires
upgrading every perp voter together or stopping the group — roll dispatcher/ingestor/bridge/mark/
funding/liquidator/BFF clients together with the wire version. No mixed-version support within perp voters.
Restart = perp snapshot + perp log replay; ingestor resumes replicated cursor; duplicate page
application idempotent by `(target, log_index, ordinal)`; spot restart independent; PostgreSQL/audit
projection for perp state is async/off hot path and still a follow-up (`#38`). A PostgreSQL/audit
projection must cover accounts/positions/funding/insurance; not on the fill path.

### 7.3 Apply invariants and performance

- Valid instrument and available collateral required for placement; initial margin/fee holds
  atomic; live-mark price band/slippage checked by BFF/risk gate before submission, checkpoint as
  backstop; checkpoint sweep cancels out-of-band risk-increasing resting orders (never reduce-only).
- Fill idempotent by `(target, log_index, ordinal)`; applied from fill price/volume/fees without
  reading/carrying mark; risk worker observes applied fill + live mark, computes post-fill health
  and submits liquidation with current `position_seq`; stale seq rejected; fill not retroactively
  rejected.
- Risk/trigger decision idempotent by deterministic `decision_id`; stale seq/epoch rejected;
  `apply` never re-evaluates against live mark; decision + outbox in same apply; fill maps back
  through sequence/binding; TP/SL not sent as untracked engine order; explicit trigger source.
- One-way net position; buy reduces short then opens/increases long; sell mirror; realized PnL on
  reduced quantity; remaining keeps entry; reduce-only cannot flip; increase may flip only if not
  reduce-only and passes projected margin/limits; margin is isolated position margin; postings to
  clearing/funding/fee/insurance accounts balance to zero; insurance pool balanced postings, never
  off-ledger; snapshot canonicalization includes all state/checkpoints/cursors/accounts; state hash
  deterministic; spot escrow equals total perp collateral liabilities and bridge reconciliation
  enforces it.
- Performance: O(1) FxHashMap position/apply; coalesced cross-target `ApplyPerpEvents` bounded by
  events/bytes (64 MiB gRPC cap is transport limit, not page budget); cumulative funding index for
  O(1) accrual + chunked sweeps bounded by postings/bytes with deterministic cursor; per-instrument
  liquidation ladders with lazy deletion/mark-side query and incremental updates; per-instrument
  conditional trigger index paged; liquidation budgets per instrument/cell/notional with bounded
  outbox and defined insurance/ADL fallback; snapshot/memory/time-byte policy; multi-target
  ingestion (not one process per symbol); keyed/paged reads + incremental aggregates and per-cell
  budget; co-locate cell with engine/oracle fleet; measure fills/s, apply p50/p99, mark scan,
  funding chunk, snapshot/restart, memory at 1M positions, multi-target ingest, mass-liquidation
  queue/insurance. Targets 100k fills/s/cell, p99 amortized apply < 10 µs/fill (entry p99 at chosen
  page size), 1M positions remain hypotheses until measured in the scale audit/benches.

## 8. Integration with existing systems

- **Match engine:** linear v1 needs no matcher change; `SymbolConfig` remains precision/fee source;
  perp `InstrumentSpec` lives in perp ledger/control plane mapped by target; renderer validates
  agreement (symbol/assets/ticks/fee policy); engine carries no leverage/position side; perp risk
  enforces before engine write; reduce-only is reservation; fills carry price/base volume/notional/
  maker-taker fees/sides; multiplier/inverse/instrument-aware fees would be engine extension later.
- **Spot ledger/bridge:** spot unchanged; reserved escrow user + existing Deposit/Withdraw with
  namespaced refs; bridge transfer table/idempotent legs; reconciliation gates new risk; spot sees
  only collateral transfers, never perp fills.
- **BFF/dispatcher/ingestor:** BFF spot+perp+options clients, perp ticket (leverage, reduce-only,
  margin mode as supported), `PlacePerpIntent`/202/status, positions/PnL/funding/liquidation/risk
  views keyed/paged, transfer route, no authoritative leverage in process memory, gRPC direct path.
  Dispatcher multi-target lanes/coalescing with claim/lease and deterministic keys; shared outbox
  for liquidation orders. Ingestor multi-target/coalescing with per-target cursor, bounded
  concurrency/slots, paged applies/`PerpIngestorSet`/D21 `PerpRouter` (2-cell split/idempotent
  postings/bindings/close-only) so 1,000 symbols do not need 1,000 deployments; unknown sequence
  grace covers engine-write/bind race; spot workers unchanged.
- **Oracle/market data:** index/mark service health/quorum/staleness/deviation, lease/leader
  publication, sharded symbol loops for thousands; high-frequency ticks to market data, not perp
  WAL; public mark/index/funding/predicted funding/next funding/OI/liquidation summary/insurance/ADL
  risk; private positions/margin/PnL/liq price/funding/risk/transfers on perp/BFF API; market-data
  `--mark-nats` subscribes with HTTP fallback and serves `markPrice` fields (see AGENTS).
- **Control plane:** `PerpLedgerService` CRD resolves symbol/shard/spot escrow, renders StatefulSet/
  Services/PDB/NetworkPolicy, instrument ConfigMap, dispatcher/ingestor/bridge and mark/funding/
  liquidation, read budget, status port/probes/metrics/scrape; risk controls leverage/OI/price
  bands/oracle health/liquidation alerts/insurance pool/adl/funding/bridge reconciliation/kill
  switch close-only; release gates block incompatible mixes; manager API/GUI/backup/monitoring.

## 9. Work breakdown (historical plan with current status)

| Workstream | Status / remaining |
|---|---|
| 0. Decisions/contract spec | **Signed off `#46a` 2026-12-22:** D1–D21 recorded in §10; normative [`perp-v1.0` contract spec](./PERPETUAL_V1_CONTRACT.md) and [`V1 capacity budget`](./PERPETUAL_CAPACITY_BUDGET.md) published; D19/D15 and remaining `#43e` migration deferred |
| 1. Perp ledger foundation | **Landed** (`perp_ledger/`, current wire v8 / snapshot v9, instruments, USDT collateral, bridge credit/debit, intents/outbox, apply, mark checkpoints, snapshots, gRPC/read, e2e tests) |
| 2. Instrument/target registry | **Landed** (bootstrap instruments, ConfigureInstrument/target, control-plane render/validation) |
| 3. Collateral bridge | **Landed #46b** (reserved spot escrow, existing spot legs, replicated BridgeTransfer, `perp-bridge`, crash-resumable, backing gate, reporting) |
| 4. Mark/index service | **Landed #46c** (`perp-mark`, multi-venue three-reference mark, quorum/staleness/deviation guards, NATS/HTTP, optional checkpoint/trigger; external-oracle evidence lab-limited) |
| 5. Position/margin core | **Landed #46d** (hold→position margin, entry/realized/unrealized PnL, partial/flip, liquidation price, per-instrument risk index, incremental OI/counts, grouped insurance, funding sweeps; 1M measured 301 ms restore, 0.75 µs p50/1.13 µs p99 apply, 5.18 ms/10k chunk, 128 B/position) |
| 6. Perp order path | **Landed** (place/cancel/amend, replicated ClaimOutbox lease, per-target coalescing, one ledger batch/page, rejected cancel handling, ingestor-confirmed amend, conditionals/decision log, TP/SL trigger worker, target close-only) |
| 7. Fill ingestion/lifecycle | **Landed** (PerpIngestorSet, repeated `--ingest`, two-target/two-engine e2e, 1,000-target claim/bind/cursor, ApplyPerpEvents/Postings, binding log, `--cell` D21 router, 100-target routing flat fixture, slot scheduler) |
| 8. Funding | **Landed** schedule/sweep/index, `perp-funding`, clip/interest/8N normalization, chunked sweeps; 1M-position sweep drill + dynamic curves remain |
| 9. Liquidation/insurance | **Landed #46f** (auction partial-first, bankruptcy price, engine-order ADL, backstop, insurance pool, clawback/socialized-loss fallback, budgets, risk-order TTL sweep, 100k drill/SLO; future cross-margin/dynamic curves/governance) |
| 10. BFF/API/UI/market data | **Landed** (perp ticket/positions/margin/PnL/liq/funding/risk/TP-SL/transfer, keyed/paged reads, wallet/positions UI, mark/funding/risk public feeds, private desk stream; 1M UI scale not a goal) |
| 11. Control plane/ops | **Landed** (`PerpLedgerService` renderer/API/GUI, workers, shard/router, images/rollout/metrics/alerts/runbooks/close-only/kill switch) |
| 12. Performance/chaos/compliance | **Partial** — scale audit benchmarks, 100k drill/SLO, HA/failover/router/bridge tests landed; capacity budget published (#46a); multi-host fabric/no-fsync evidence (#10), broader crashes and compliance/KYC/reporting (D15 postponed) remain |

Suggested milestones history: M0 design gate, M1 shadow ledger/bridge/mark/position state, M2
isolated trading + 1M single-cell or shard trigger, M3 production candidate (funding/liquidation/
insurance/ADL/bridge/oracle failure/load/chaos), M4 scale (cross margin/hedge/inverse/multi-
collateral/unified margin) — M0–M2 landed; M3 mostly landed with production evidence/compliance
gaps; M4 deferred.

## 10. Decision log (D1–D21, signed off for V1 2026-12-22)

All decisions below are recorded in the versioned [`perp-v1.0` contract
specification](./PERPETUAL_V1_CONTRACT.md); capacity figures are in the published
[`V1 capacity budget`](./PERPETUAL_CAPACITY_BUDGET.md).

| ID | Decision | Status (V1 sign-off 2026-12-22) |
|---|---|---|
| D1 | Position/collateral authority | **DECIDED v1:** separate perp ledger + bridge (unified only if D19 reopens) |
| D2 | Margin mode | **DECIDED v1:** isolated margin per `(user, instrument)`; cross/portfolio later via D19 |
| D3 | Position mode | **DECIDED V1:** one-way net position per `(user, instrument)`; hedge mode deferred to a future major spec |
| D4 | Collateral/asset | **DECIDED V1:** USDT-only collateral/quote/settlement, perp accounts, reserved spot escrow, idempotent bridge; multi-asset/cross/chain rails deferred |
| D5 | Contract shape | **DECIDED V1:** linear base-quantity perpetual, multiplier 1, USDT quote/settlement; inverse/quanto/futures/options deferred |
| D6 | Index/mark price | **DECIDED MVP/V1:** trimmed multi-venue index + three-reference median (`P1`/`P2`/`P3`), source quorum/freshness/deviation guards, mark not clamped; external licensed/multi-site evidence lab-limited |
| D7 | Funding | **DECIDED V1:** 8h default, 1/2/4h configurable with `8/N` normalization, clamped venue rate + interest, explicit per-instrument `Mark`/`Index` notional (default `Mark`), cumulative price-weighted index, 10k default resumable chunks, no separate funding fee; dynamic premium curves and completed 1M sweep drill remain later work |
| D8 | Liquidation/shortfall | **DECIDED MVP/V1:** mark-price partial-first liquidation, bankruptcy-price settlement, engine-order ADL + insurance-vault backstop, grouped insurance → ADL margin clawback → pro-rata socialized loss; cross-margin/dynamic curves/governance deferred |
| D9 | Leverage/risk limits | **DECIDED V1:** replicated notional margin/leverage tiers, `max_leverage`/`max_position`/`max_order`, price band, mark age/deviation guards, fill-time margin recheck; defaults 20×/1% maintenance/500 bps; no protocol global OI cap (listing/operator risk policy bounds it; additive config extension if needed) |
| D10 | Reduce-only enforcement | **DECIDED V1:** risk-layer derived open-volume reservation (sibling orders + triggered conditionals), flip guards at placement/amend/trigger/fill, engine sees normal reduce-only order; engine flag only if races require it |
| D11 | Perp-ledger ordering/sharding | **DECIDED V1:** user-range cells aligned with spot/order-system, engine per symbol, cross-cell postings+clearing; static two-shard slice landed; remaining migration/router journal/fencing deferred with `#43e` (one cell default) |
| D12 | Performance target | **DECIDED V1:** verified 1M-position cell, fill apply p99 < 10 µs/fill entry target (measured ~1.1–1.6 µs), 100k decision SLO p99 ≤ 50 µs / drain ≤ 2 s; `100k fills/s/cell` remains a scale target pending multi-host/fabric evidence (#10), not a V1 single-host guarantee |
| D13 | Release/versioning | **DECIDED V1:** independent perp ledger **wire v8 / snapshot v9** (`MRPPSNAP`), independent Raft group/`PerpLedgerService`, spot untouched; v6/v7/v8 snapshots load, older rejected; upgrade all voters together or stop the group; roll coupled workers/BFF with wire changes |
| D14 | Fee policy | **DECIDED V1:** per-instrument maker/taker rates charged by the ledger from its replicated spec (engine order fee rates pinned to zero), no funding fee, liquidation fee charged on liquidation close into the liquidation/insurance waterfall; fees post to `Fee` account; tier/rebate schedule is per-listing business policy |
| D15 | Compliance/reporting | **Deferred/postponed with user management:** jurisdiction, KYC, retention, surveillance, tax and private-data isolation must be resolved before public user launch; not a technical V1 blocker |
| D16 | API/UI scope | **DECIDED V1:** native `/api/v1` perp state/positions/conditionals/wallet/order routes, documented `/fapi/v1` subset, public mark/funding/index feeds and private stream; terminal positions/conditionals/wallet/risk panels; combo/advanced order types and full Binance account/alias parity deferred |
| D17 | Perp chart of accounts | **DECIDED V1:** `User`, `External`, `Clearing(asset)`, `Funding(asset)`, `Fee(asset)`, `Insurance(pool)` accounts; balanced zero-sum postings for fills/funding/fees/liquidation/ADL/socialized loss, no off-ledger PnL |
| D18 | Bridge/escrow model | **DECIDED V1:** idempotent `perp-bridge` + durable transfer table in perp ledger; spot escrow reserved user via existing `Deposit`/`Withdraw` with namespaced refs; reconciliation gates new risk (`bridge_not_backed`), cancellations/reductions continue |
| D19 | Cross-product margin | **Deferred out of V1 (P3):** separate accounts in V1; define aggregator/unified fallback before pro/MM launch |
| D20 | Mark transport/WAL budget | **DECIDED V1:** off-ledger mark; zero mark bytes on normal placements/fills; decisions carry mark/epoch/sequence/evidence; funding carries cumulative index; optional ~60 s coarse checkpoint backs reads/restart and sweeps out-of-band risk-increasing orders (never reduce-only); no tick stream or mark-vs-fill ordering claim; external attestation open |
| D21 | Event routing/cross-cell fills | **DECIDED V1:** one cell + multi-target coalescing `PerpIngestorSet`; sharded router binding log `(target, engine_sequence, cell)` + `ApplyPerpPostings` two-posting/clearing + close-only completeness contract; engine tag rejected |

### Sign-off record

The `#46a` design gate is satisfied as of 2026-12-22: remaining decisions D3, D5, D7, D9, D10,
D12–D17 and D20 plus API scope are signed off above; the V1 capacity budget is published in
[`PERPETUAL_CAPACITY_BUDGET.md`](./PERPETUAL_CAPACITY_BUDGET.md); and the normative V1 contract
is versioned as [`perp-v1.0`](./PERPETUAL_V1_CONTRACT.md) (compiled identifier
`matchengine_perp_ledger::V1_CONTRACT_SPEC_VERSION = "perp-v1.0"`). D19, D15 and the remaining
user-range migration/router journal pieces (`#43e`) stay deferred; they do not block this V1
sign-off.

## 11. Test and acceptance plan (retained, with landed coverage)

- Property/model tests: long/short PnL, average entry, partial close/flip, price-weighted funding,
  tiered margin, liquidation price, price-band math, rounding/overflow/reference model, randomized
  seeded traces — covered by ledger unit/property tests and position/margin benches.
- Formula conformance: Binance/OKX/Bybit mark/funding examples (median components, 8/N normalization,
  cap/clamp) to documented precision; three-reference mark tests and worked example in `MARK_PRICE.md`.
- Determinism/replay: same decision/execution/funding/intent stream → same state hash on every voter
  and after restart; duplicate decisions ignored; stale position/order sequences rejected; replay
  never re-evaluates against a live mark — covered by state-hash/e2e/snapshot tests.
- Bridge: spot→perp→spot round trips, duplicate transfer, worker crash between ledgers, escrow/
  liability reconciliation after restart, stuck alert — covered by `perp_bridge.rs`.
- Integration: BFF→intent→dispatcher→engine→ingestor→position; cancel/amend/partial/reduce-only/
  TP-SL/202/close-settle — covered by `perp_pipeline.rs`, `perp_ha.rs`, `perp_router_ha.rs`,
  `perp_router.rs`, `target_scale.rs`, `order_system` tests; options/spot share BFF patterns.
- Failure/isolation/load/chaos listed in the original plan: leader kill/engine leader change/mark
  staleness/oracle divergence/liquidation failure/insurance depletion/snapshot late join/bridge
  worker loss, spot/perp release independence, 100k fills/s/1M positions/1-3 s marks/60 s checkpoint,
  decision rate/funding boundary/snapshot/restart/apply/query latency, zero mark bytes on normal
  fills/placements, oracle manipulation/price-band/grouped-pool ADL/cascade/auth/private data/audit.
  Current evidence: `PERFORMANCE.md` (positions/positions bench, 100k drill/SLO), `tests/perp_*.rs`,
  `tests/perp_ha.rs`, `tests/perp_router_ha.rs`, lab HA matrix and the published
  [`V1 capacity budget`](./PERPETUAL_CAPACITY_BUDGET.md); remaining multi-host/fabric,
  production compliance and live cross-margin/portfolio are tracked in TODO (`#10`, D15, D19).

## 12. Main risks and mitigations (kept)

Mark updates overload WAL → off-ledger mark/decision-only fields/optional checkpoint; bridge/escrow
mismatch/stuck → idempotent IDs, durable table, reconciliation alert/risk gate; two ledgers to
operate → reuse patterns, independent backups/rollouts/shared runbooks; feature release coupling →
separate perp wire/snapshot/service, untouched spot, stable bridge/engine interfaces; oracle
manipulation/stale mark → multi-source robust aggregation, deviation/staleness halt/circuit breaker,
public audit; liquidation cascade/insurance depletion → grouped/capitalized pools, incremental
partial liquidation, ADL/socialized loss, OI/leverage caps/drills; collateral/position divergence →
one perp Raft log, idempotent event ids, state hash/reconciliation; apply/memory growth → O(1),
cumulative funding, COW/incremental snapshots, user-range sharding, retention limits; cross-symbol/
cell ordering → isolated v1, perp log total order, clearing-account pattern before cross margin;
reduce-only race → reservation/recheck/fill guard/engine flag if needed; cross-product margin gap →
clean perp boundary, D19 aggregator/fallback before pro/MM launch; regulatory/audit → jurisdiction/
KYC/retention/surveillance/private-data isolation before launch; scope explosion → fixed linear/
isolated/USDT v1 and explicit deferrals.

## 13. References

[`PERPETUAL_SCALE_AUDIT.md`](./PERPETUAL_SCALE_AUDIT.md) (capacity, 1M positions, WAL/snapshot math),
[`PERPETUAL_INDUSTRY_NOTES.md`](./PERPETUAL_INDUSTRY_NOTES.md) (venue mechanics/sources),
[`FEE_DEDUCTION.md`](../spot/FEE_DEDUCTION.md) §3.2 (risk layer owns margin/PnL/liquidation),
[`IN_MEMORY_ASSET_MANAGEMENT.md`](../spot/IN_MEMORY_ASSET_MANAGEMENT.md) (single-writer/journal/
projection principles), [`LEDGER_SCALING.md`](../LEDGER_SCALING.md) and
[`LEDGER_SCALE_DESIGN.md`](../LEDGER_SCALE_DESIGN.md) (user-range cells/clearing),
[`ORDER_TYPES_V11.md`](../ORDER_TYPES_V11.md) (reused order/STP semantics),
[`MATCH_RESULTS.md`](../MATCH_RESULTS.md) (event cursor/idempotency/retention),
[`VOTER_SIZING.md`](../VOTER_SIZING.md) (3/5-voter constraints), and the current service docs
[`perp_ledger/README.md`](../../perp_ledger/README.md), [`MARK_PRICE.md`](./MARK_PRICE.md),
[`LIQUIDATION_AND_FUNDING.md`](./LIQUIDATION_AND_FUNDING.md), [`PERPETUAL_MVP.md`](./PERPETUAL_MVP.md).
