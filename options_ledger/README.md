# ♾️ Options service — ledger

> **Top-level service:** Options · **Shared peers:** [Spot](../README.md#spot-service) ·
> [matching engine](../match_engine/README.md) · [market data](../market_data_system/README.md) ·
> [order entry](../order_system/README.md) · [trading terminal](../trading_terminal/README.md) ·
> [control plane](../k8s_control_plane/README.md)

The options ledger is the product-specific state machine for the options service. It owns option
contracts, USD collateral and holds, signed positions, premium/margin reservation, the engine write
outbox, and deterministic expiry settlement. It is a **separate crate, process, Raft group, wire
version and snapshot version** from the spot ledger: the two services roll independently, and spot
funds enter or leave options only through the idempotent collateral bridge.

V1 is **European, cash-settled**, with the QQQ/USD reference shape (100 shares per contract, USD
premium and settlement). Pricing and risk are **off-ledger**: a pricer publishes a replicated risk
policy and mark checkpoint, and the ledger only consumes those numbers. Longs pay premium in full;
shorts post stress-based initial/maintenance margin with policy leverage caps (5× standard / 8×
market maker); premium is never the margin base. See
[`docs/options/OPTIONS_SYSTEM_DESIGN.md`](../docs/options/OPTIONS_SYSTEM_DESIGN.md) and
[`docs/options/OPTIONS_MARGIN_AND_LEVERAGE.md`](../docs/options/OPTIONS_MARGIN_AND_LEVERAGE.md).

**Status:** V1 is implemented and tested — contracts and declarative bootstrap,
risk policy/checkpoint/mark, collateral and the spot bridge, premium/IM reservation, the replicated
submit/cancel/amend outbox with leases, the dispatcher (sole engine writer) and ordered ingestor,
fills into signed positions with premium/margin accounting, margin quotes and account risk,
paged deterministic expiry settlement with insurance/shortfall accounting, and the
`options-expiry`/`options-risk` phase and risk-close workers, deployed as batched children
(one expiry and one risk process per cell) of one combined `options-worker-supervisor` pod. The **off-ledger
`options-pricer`/risk service** is part of the stack: Black-Scholes marks, IV/Greeks, the stress
checkpoint, source quorum/staleness/deviation guards, NATS mark publication and the HTTP chain
read model. The status listener also serves a read-only `/console/` (accounts, positions, orders,
contracts, outbox/leases and the bridge) linked from the manager via `spec.consoleHost`. The
order-entry BFF lives in
[`order_system/`](../order_system/README.md): an options target reserves premium/IM through this
ledger, and the BFF serves native `/options/v1` plus a signed Binance-compatible `/eapi/v1` REST
subset. The `OptionLedgerService` control-plane cell and the chain-first terminal complete the stack
([`k8s_control_plane/`](../k8s_control_plane/README.md),
[`trading_terminal/`](../trading_terminal/README.md)); the UI-4 strategy/IV surface and the private
user-data WS (#49c) are implemented (see [`docs/options/README.md`](../docs/options/README.md) and
[`OPTIONS_WEBSOCKETS.md`](../docs/options/OPTIONS_WEBSOCKETS.md)). The daily-expiry/next-date rotation (#56) is implemented:
the control plane renders the resolved contract set, the ledger bootstrap watches its files, and a
new date enters through reloadable target files without rolling the ledger or workers. The live-contract billboard design (terms, engine, feed,
ledger, grouping, phase, settlement) is in
[`docs/CONTRACT_BILLBOARD.md`](../docs/CONTRACT_BILLBOARD.md).

![Options 500-strike virtualization stress view](../docs/options/trading-terminal-options-stress.jpg)

*The terminal's Vite dev stress fixture (`?optionsStress=500`): 500 synthetic QQQ strikes, 31 mounted rows and the full 500-strike scroll body. It exercises the terminal's windowed chain; production uses the live options chain.*

The live QQQ reference cell lists the full **82-contract** `qqq-261225` chain (strikes 400–800 in
10-point steps, calls and puts) in one 3-pod packed supervisor shard (`me-qqq-options`), with one
engine child per contract per pod. The 500-strike image above is the dev-only `?optionsStress=500`
fixture; the quickstart lab runs 146 contracts across four expiries (three 21-strike daily chains
plus the 20 static contracts). Risk/expiry and the dispatcher, ingestor and bridge run as children
of one combined `options-worker-supervisor` pod from a single `workers.json`. The workers are
**batched per cell**: the reference 82-contract cell runs one `options-risk` child (a repeated
`--contract` list) and one `options-expiry` child (per-contract terms in `expiry-0.json`) plus the
three singletons — 5 children rather than 167. Adding a strike or a date updates the ConfigMap; the
risk child's arg list changes or the expiry child's content-hash name changes, and the supervisor
replaces just that child without a pod restart. Each contract keeps a 30 s spec cache, short-circuits
once settled, and the idle cadence (1 s by default) is a local timer check rather than a ledger read.

## 🗺️ Service map

| Piece | What it does | Where |
|---|---|---|
| **`options-ledger`** | Raft state machine: contracts, USD collateral/holds, positions, risk checkpoints, intents/outbox, expiry settlement, bridge transfers | this README |
| **`options-dispatcher`** | Sole engine writer. Claims pending submit/cancel/amend records under a replicated lease, reads claimed orders in one `GetOrders` batch, caches immutable contract→target mappings, groups by target and coalesces one engine `Batch` | this README |
| **`options-ingestor`** | Ordered fill/lifecycle ingestion (`ApplyOptionEvents`); one long-poll loop per target in both `--ingest` and `--targets` supervisor modes | this README |
| **`options-bridge`** | Spot escrow ↔ option collateral worker: deposit, withdraw, reconcile, stuck-transfer reporting and the `bridge_not_backed` gate | this README |
| **`options-cli`** | Contract/account/position/risk/settlement/liquidation admin, `admin-close` contract rotation, `reschedule-contract` session schedule repair, membership, stats, state digest and pending-outbox reads; `cancel-engine-order` cancels one resting engine order over gRPC for `httpWrites: false` recovery | this README |
| **`options-pricer`** | Off-ledger marks/IV/Greeks, stress checkpoint (`SetRiskCheckpoint`), NATS mark view and HTTP chain/surface read model | this README |
| **`options-expiry`** | Close-only cutoff, expiry halt, working-order cancellation, source-quorum settlement price, paged `SettleExpiryBatch`, optional delist | this README |
| **`options-risk`** | Bounded health sweep, stale-mark gate, working-order cancellation and forced `LiquidateOptionPosition` with the insurance/shortfall waterfall | this README |
| **`options-worker-supervisor`** | Runs the stateless options workers: one batched expiry and one batched risk child (or one per `contractsPerWorker` shard) plus the dispatcher/ingestor/bridge singletons from one rendered `workers.json` in a single pod per cell; `options-expiry` reads `expiry-N.json`; start/stop in `rolloutBatch` batches per tick, bounded restart backoff and `/health`/`/ready`/`/processes` | this README |
| **Matching engine** | Executes the option order as a normal limit/market engine order; one unchanged engine/Raft group per contract | [`match_engine/`](../match_engine/README.md) |
| **Spot ledger** | Source of collateral; `Deposit`/`BridgeWithdraw` move USDT through the bridge escrow user | [`ledger/`](../ledger/README.md) |
| **Order entry BFF** | Reserves premium/IM with `PlaceOptionIntent`, returns a durable intent, then the dispatcher submits it | [`order_system/`](../order_system/README.md) |

## 🔄 Lifecycle at a glance

```text
underlying/index + option quotes
   │ options-pricer (Black-Scholes, IV, Greeks, stress grid)
   ├─ SetRiskCheckpoint (replicated) ──► options ledger margin checks
   └─ NATS mark view + GET /v1/chain ──► market data / terminal
spot USD/USDT
   │ options-bridge deposit (idempotent, replicated transfer table)
   ▼
option collateral ── PlaceOptionIntent (premium for buys, stress IM for sells; submit outbox)
   │                         │
   │                         ├─ options-dispatcher (sole engine writer; ClaimOutbox lease)
   │                         │    └─ engine Batch (Place/Cancel/Amend)
   │                         │         └─ BindOptionOrder
   │                         ▼
   │                  options-ingestor (ordered engine events)
   │                         └─ ApplyOptionEvents
   ▼
signed position + premium/margin accounting
   └─ SettleExpiryBatch ──► intrinsic cash settlement, margin release, insurance/shortfall
```

- **Buy:** the premium plus fee is reserved in the user's available collateral and consumed on fill.
  A long position carries no margin.
- **Sell:** stress-based initial margin plus fee is reserved; the position keeps the margin and
  releases it proportionally on a partial close or in full at settlement.
- **Reduce-only:** closes/reduces without new initial margin and cannot flip the position; sibling
  reduce-only working volume is reserved through a derived index.
- **Risk gates:** a stale/missing checkpoint blocks new short risk (a paid-in-full buy still works),
  an explicit under-backed bridge observation blocks new risk, and a close-only target allows only
  cancels/reductions. The ordered ingestor retries a page that references an unbound engine
  sequence for `--unknown-sequence-grace-ms` (default 30 s, `0..=60000`) before writing the
  close-only gate; a worker restart can otherwise race the dispatcher's bind replay. An operator
  `open-target` clears the gate and the halted ingestor resumes on its next poll without a pod
  restart, replaying the page from its persisted cursor.

## ♾️ The ledger

- **Raft/WAL:** the shared `matchengine-raft` segmented `LogStore` plus one apply task. WAL fsync
  defaults to every append; `--wal-fsync-ms N` batches it. `--snapshot-logs`,
  `--snapshot-interval-ms` and `--max-snapshot-bytes` control snapshots.
- **Wire v3 / snapshot v5:** versioned postcard commands/responses and an independent snapshot
  format (`MROPTSNP`, version 5). Snapshot v5 adds the replicated user-side fill history
  (`OptionFillRecord` rows keyed by `(log_index, ordinal, order_id)` with trade id, price/volume,
  notional, signed fee and asset, maker/taker, realized PnL, taker timestamp and persisted
  clientOrderId; reads filter by user/contract/order/fromId/time/limit); v4 added the durable
  `order_id -> clientOrderId` mapping; v2 added `LiquidateOptionPosition` and the frozen
  liquidation-decision log; v3 adds the frozen `penalty` field to that record. v4/v3/v2
  snapshots still load (fill history and the mapping default empty, penalty to zero) and are
  rewritten as v5 on the next snapshot; v1 snapshots are rejected. Wire v2 is not accepted, so
  upgrade every options voter and worker together or stop the group. The option schema is not
  the perp schema and does not share a mixed-version rolling upgrade with the spot or perpetual
  trains.
- **Snapshots:** state is copy-on-write (`Arc<OptionState>`); a snapshot takes an O(1) Arc under the
  lock and encodes off-lock. A write that overlaps the encode pays one state copy. `/metrics`
  exposes `options_snapshot_count`, `options_snapshot_last_{duration_ms,clone_us,encode_ms,write_ms,bytes}`,
  `options_apply_cow_clones` and `options_apply_cow_last_us`. The #57 release-bench rerun at
  100k/1M positions across 128 contracts measured: 100k snapshot 6.2 MiB, 22.8 ms total
  (11 ms encode, 9 ms write), <1 µs Arc clone, overlapping COW copy 2.59 ms; 1M snapshot 61.1 MiB,
  213.4 ms total (175 ms encode, 34 ms write), <1 µs Arc clone, overlapping COW copy 88–152 ms,
  restore/rebuild/validate 0.83 s. See the full
  [acceptance table](../docs/options/OPTIONS_LEDGER_ACCEPTANCE.md).
- **History reads:** `orders_page`, `pending_outbox`, `liquidations:<user>` and `settlements:<user>`
  iterate derived indexes; `accounts_page` reads the account `BTreeMap`. No page scans the full
  map or sorts before truncation.
- **Contract:** `OptionContractSpec` with target/symbol ids, underlying/quote/settlement/premium
  assets, multiplier (100 for the QQQ reference), strike, right (call/put), European exercise, cash
  settlement, expiry/last-trade/settlement timestamps, tick/lot/min/max/position/exercise caps,
  price band, max leverage, fee rates and insurance pool. V1 enforces **one contract per engine
  target**.
- **Risk policy:** per underlying — standard/market-maker leverage caps, IM/MM floor rates and
  buffers, optional short-notional/short-contract/open-interest caps, close-only/liquidation health
  thresholds, and checkpoint max age.
- **Risk checkpoint:** per underlying — underlying price, epoch and one mark per contract with
  `mark`, `iv`, `stress_im_per_contract` and `stress_mm_per_contract`. Placements that need margin
  are rejected with `stale_risk`/`risk_checkpoint_missing` outside the policy window. A short
  placement's `expected_risk_epoch` may trail the current checkpoint epoch by up to
  `RISK_EPOCH_ACCEPT_WINDOW` (5) epochs; older or future epochs reject with `stale_risk`. Paid-in-
  full buys and reduce-only orders ignore the expected epoch, and the quote is always recomputed at
  apply time with the current checkpoint.
- **Margin:** `N = max(S, K) × multiplier × contracts`;
  `IM = ceil(im_buffer × max(stress_im × q, im_floor × N, N / L_max))`;
  `MM = ceil(mm_buffer × max(stress_mm × q, mm_floor × N))`. The quote endpoint returns premium,
  notional, IM/MM, fee, required hold, effective leverage, max contracts and the risk epoch.
- **Outbox:** `PlaceOptionIntent` / `CancelOptionIntent` / `AmendOptionIntent` append a pending
  outbox record in the same replicated entry as the collateral/position mutation. `ClaimOutbox`
  takes a replicated lease (1–300 s), the dispatcher writes the engine, then `BindOptionOrder`
  seals a placement's engine sequence. An accepted amend appends `AckAmendDispatch`, or the
  additive `AckAmendDispatchAt { order_id, engine_sequence }` carrying the new sequence from the
  engine's `Amended` response (appended last so existing postcard variant indices stay stable);
  the dispatcher does not reprice or bind terms, so the ingestor applies the ordered engine events
  (an earlier fill against the old terms and sequence, then the `Amended` event confirms the new
  open volume and binds the new sequence). An unclaimed amend is rejected first; once acked, a
  cancel can address the amended sequence and pending terms directly even if the `Amended` event
  is lost, while an in-flight amend is dispatched before the queued cancel. A full fill retires a
  pending cancel/amend; cancels and binds are idempotent under deterministic client keys. A target
  removed from the dispatcher target file no longer blocks terminal cleanup: records for contracts
  that are halted/settling/settled/delisted or past `last_trade_ts` are still claimable (and wake
  `AwaitPending`) and the dispatcher terminalizes them in the ledger without an engine write
  (`CancelOptionOrder` for cancels, `RejectOptionOrder` for unbound submits, `ExpireOptionOrder`
  for pending amends), releasing holds and retiring outboxes; active contracts still require a
  configured target. The expiry worker force-expires working orders after a 30 s cancel grace when
  the target/engine is gone, finalizing holds and outboxes before settlement. On a target-file
  reload, the ingestor makes a bounded zero-wait drain of already-pending engine pages before it
  drops a removed target; the worker supervisor gives removed/changed expiry/risk/dispatcher/
  ingestor/bridge children a 30 s SIGTERM drain before escalating to SIGKILL.
- **Fills:** one engine fill event per taker is applied atomically for both sides. The ledger moves
  premium from the buyer's hold to the seller, books fees, updates signed positions and releases or
  keeps margin. Dedupe is by `(target, log_index, ordinal)` with a bounded seen-fill ring. Amend
  `new_volume` is the new open volume: confirmation sets `volume = filled_volume + new_volume` and
  reconciles the hold to the amended target after any pre-amend fill. A fill ordered before a
  dispatcher-settled cancel is still applied without resurrecting the cancelled order (a partial
  late fill keeps the terminal state; a completing fill makes it `filled`), and short margin falls
  back to available collateral if the dispatcher already released the hold.
- **Engine rejections:** a `Rejected` engine event is not itself a ledger transition. Rejected
  amends and cancels reference the resting order's existing sequence while the engine leaves that
  order live (`amend_would_cross`, `order_not_found`), so the ingestor skips the event and the
  dispatcher settles the intent from the same engine response (`RejectAmend`, `CancelOptionOrder`
  or `RejectOptionOrder`). Terminating the resting order from the event would orphan it in the
  engine book and release its hold.
- **Account health:** `health = (available + short margin + mark-to-market short PnL) / MM`,
  computed from the latest replicated checkpoint and only the requested user's positions. Close-only
  starts at `health <= close_only_health` (1.25 default) and forced close at
  `health <= liquidation_health` (1.00 default); a close-only account can only cancel or reduce,
  so new opening orders (including buys) are refused while reduce-only orders stay available.
- **Risk close:** `LiquidateOptionPosition` validates the fresh mark epoch, position sequence,
  price band and health, releases the short's margin, pays the execution cost from available
  collateral, then draws the insurance pool and records any residual `shortfall`. It is idempotent
  by `decision_id` and stores a frozen `OptionLiquidation` record (reason, evidence, mark, execution
  and bankruptcy prices) for replay and operator audit. A user balance never goes negative.
- **Expiry settlement:** `SettleExpiryBatch` requires the contract to be past `expiry_ts` and to
  have no non-terminal orders, records one immutable `ExpirySettlement` per epoch, then settles
  positions in user order with `max_positions` paging (`0` = all). Longs receive intrinsic value;
  shorts release margin, pay with available collateral, draw the insurance pool for any shortfall,
  and any remainder is recorded as `shortfall` — a user balance never goes negative. A settled
  position is removed from state and reads as `null`; the contract status becomes `settled`.
  `settling` accepts no new orders (including reduce-only), so a late order cannot race the
  settlement pages; `delisted` also requires no live orders.
- **Administrative chain close (`AdminCloseContract`):** a single replicated command for chain
  rotation. It force-expires every non-terminal order for the contract (release every premium and
  margin hold, clear cancel/amend pending state, retire the outbox records and leases, release
  reduce-only reservations), records/reuses one `ExpirySettlement`, settles every open long/short
  position through the same intrinsic/insurance/shortfall waterfall (releasing short margin),
  removes all positions and target gates, and marks the contract `Delisted`. An explicit positive
  price is used when supplied (the control plane can pass `settlementPrice`); otherwise the
  contract fallback price or a fresh replicated checkpoint `underlying_price` is required, and a
  stale/missing checkpoint rejects without inventing a price. Repeating the command after terminal
  close is an idempotent no-op; late engine fills for `Settled`/`Delisted` contracts are ignored.
  The expiry worker drives this path when `OptionExpiry.spec.adminClose` is set, without waiting
  for the expiry calendar or engine cancel grace. User collateral that was frozen in holds or
  position margin returns to available or settles through the clearing/insurance boundary in the
  same apply, so every user's held bucket returns to zero and the double-entry invariant holds.
- **Bridge:** a replicated transfer table with `pending`/spot-source/spot-destination/options-applied
  states, per-user history, liability/backing reads and a `bridge_not_backed` gate. Reconciliation
  compares the spot escrow balance with total option collateral liability.
- **Retention:** a full close, liquidation or settlement removes the position instead of keeping
  a zero-size row; a residual-margin zero-size row is invalid and fails `validate`. Settlement
  completion removes its page cursor, delist removes the target gate and reduction reservations,
  and both local restart and learner `InstallSnapshot` trim closed rows. Terminal orders are capped
  at 100,000, bridge transfers at 10,000, and seen fills are a 1,000,000-entry ring; event cursors
  advance with committed ingestion. Snapshot v2 carries the retained tables, liquidation decisions
  and the derived indexes rebuilt on load. The terminal contract ring is capped at 10,000;
  per-user settlement records at 500,000; margin/liquidation decisions at 100,000 each; transfer
  idempotency records at 100,000; insurance pools at 1,024 (empty unreferenced pools are removed
  with their contract). Pruning is by sorted key, not wall-clock. Rows removed by a cap are
  appended to `<archive-dir>/terminal.jsonl` by a bounded background writer when `--archive-dir`
  is set (coalesced batches, `sync_data` per drained batch, explicit overflow warning, drain/join
  on drop). Derived per-contract and per-user open-order indexes back the order history reads;
  bridge stats/liability use incremental counters and an asset liability accumulator.
  Risk-checkpoint marks for unknown/terminal contracts are ignored (counted as
  `options_ignored_marks`, not fatal), and a fill-side reduce-only guard drops the excess instead
  of opening the opposite side.

## 🔌 API

The gRPC service is `matchengine.options.v1.LedgerApi` (`proto/ledger.proto`), versioned postcard
payloads. Writes are leader-routed; reads accept `min_seq` for read-your-writes and may target a
follower. `ReadRequest.binary` returns a postcard payload for hot internal reads; the default
remains JSON for operator/UI consumers. The client tries the member set first (follower-preferred)
and follows a stale follower's leader hint; a mixed-version voter that ignores the binary flag is
handled by a JSON fallback. `SubmitBatch` accepts 1..=128 non-nested commands as one caller batch.
`WaitOrders` blocks on the applied-sequence watch for per-order submit/cancel/amend predicates
(with an optional `min_seq` barrier and per-item wait capped at 5 s) and returns a coherent view
page. `GetOrders` batches up to 4096 order ids in one state lock (the dispatcher reads its claimed page
with it and falls back to bounded-concurrency single reads on an older voter). The dispatcher
caches immutable contract→target mappings after first use, so warm batches issue no per-tick
contract-spec RPCs. In the target-file supervisor mode, `options-ingestor` runs one independent
long-poll loop per target so one contract's event wait does not delay another; an older voter
without `WaitOrders` falls back to BFF polling. The client's
`user_state_after`/`orders_after` variants carry an explicit `min_seq` barrier; the BFF options
private stream uses them for per-contract order/fill updates and reserves the ledger-wide
`user_overview_after` read for a gap/reconnect.

JSON reads (`Read`) include:

- `contract:<id>`, `contracts` (via stats/bootstrap)
- `account:<user>:<asset>`, `positions:<user>`, `position:<user>:<contract>`,
  `positions_page:<after_user>:<after_contract>:<limit>`,
  `positions_by_contract:<contract>:<start_user>:<limit>`. The two bounded position pages
  return `OptionPositionPage` with a page-level `contracts` map, a `marks` map and flat
  `positions` rows, so a 512-row risk page carries one contract spec per distinct contract
  instead of cloning it into every row; the client decodes the same shape.
- `risk:<user>:<contract>`, `contract_risk:<contract>`, `mark:<contract>`,
  `risk_checkpoint:<underlying>`; OI/position counts are maintained incrementally per contract,
  so these reads do not scan the position table
- `liquidation:<decision_id>`, `liquidations:<user>:<limit>`
- `margin_quote:<user>:<contract>:<side>:<price>:<volume>:<reduce_only>:<margin_mode>:<leverage>:<now_ms>`
- `settlement:<contract>`, `settlement:<contract>:<user>`, `settlements:<user>`
- `order:<order_id>`, `order_by_sequence:<target>:<sequence>`,
  `open_orders_by_contract:<contract>:<limit>`, `outbox:<limit>`, `target:<target>`
- `insurance:<pool>`, `bridge:<transfer_id>`, `bridges:user:<user>:<limit>`,
  `bridges:pending:<limit>`, `bridges:<state>:<limit>`, `bridge_stats`, `bridge_liability:<asset>`,
  `bridge_backing:<asset>`
- `stats`, `cluster`, `state_hash` / `state_digest`

`options-ledger --status-addr` serves `GET /health`, `/ready`, `/metrics` and a read-only
`/console/` (shared `ledger/web/console-lite` assets). The console shows node/cluster state,
accounts, positions, orders, contracts, outbox/leases and the bridge, with `/console/api/summary`
and `/console/api/lookup` as its JSON reads; there is no console command or write route.
The renderer always adds a pod-0-pinned `<name>-console` Service; `spec.consoleHost` on an
`OptionLedgerService` adds an Ingress, and the manager's **options** view links to
`http://<consoleHost>/console/`. Metrics include Raft state,
`options_state_seq`, account/hold/contract/position/order/settlement/liquidation counts, outbox and
lease counts, insurance and bridge gauges, submit coalescing counters and `AwaitPending` counters.

## ▶️ Run

Start one ledger voter, initialize it and configure the reference contract:

```bash
options-ledger --id 1 --api-addr 127.0.0.1:7200 --raft-addr 127.0.0.1:7201 --init \
  --bootstrap-contracts ./contracts.json \
  --bootstrap-risk-policy ./risk-policy.json

options-cli set-risk-policy --underlying QQQ --max-leverage-standard 5 \
  --max-leverage-market-maker 8 --im-floor-rate 0.05 --mm-floor-rate 0.03 \
  --im-buffer 1 --mm-buffer 1 --max-risk-age-ms 5000

options-cli set-risk-checkpoint --file ./checkpoint.json
options-cli quote --user 7 --contract 1 --side sell --price 100 --volume 1 --now-ms 1798761600000
options-cli settle-expiry --contract 1 --epoch 1 --settlement-price 600 \
  --settlement-ts 1798761600000 --evidence qqq-close
options-cli liquidate --decision-id 1 --user 8 --contract 1 --mark-epoch 2 \
  --execution-price 120 --reason margin_call --evidence 'health=0.40'
```

Cancel one resting engine order through the gRPC `MatchEngineApi` when HTTP writes are disabled
(for example an orphaned order left by an old rejected-amend bug): read the order JSON from the
engine and pipe it into `cancel-engine-order` (`--order -` reads stdin):

```bash
curl -sS -X POST http://127.0.0.1:21215/read -H 'content-type: application/json' \
  -d '"orderbook_order:194"' | jq -r .Ok | \
  options-cli cancel-engine-order --engine 127.0.0.1:21215 --order -
```

Publish the off-ledger risk checkpoint and chain read model:

```bash
options-pricer --ledger-addr 127.0.0.1:7200 \
  --underlying-id 1 --underlying-price 500 \
  --risk-policy-file ./risk-policy.json \
  --contracts-file ./risk-contracts.json --quotes-file ./quotes.json \
  --nats-url nats://127.0.0.1:4222 --nats-prefix options.match-eu-1 \
  --addr 127.0.0.1:24810

curl 'http://127.0.0.1:24810/v1/chain?underlying=1&limit=50&offset=0'
curl 'http://127.0.0.1:24810/v1/chain?expiry_ts=1798761600000&right=call&limit=50'
curl 'http://127.0.0.1:24810/v1/surface?expiry_ts=1798761600000'
```

`risk-contracts.json` is an array of
`{"contract":1,"underlying":1,"strike":"500","expiryTs":1798761600000,"right":"call","multiplier":"100"}`;
`quotes.json` is an array of
`{"contract":1,"bid":"10.2","ask":"10.4","last":"10.3","volume":"5","openInterest":"100","tsMs":0}`
(`tsMs: 0` uses the fetch time). Quotes and `mark`/IV are **per share** (the
engine/ledger price convention); `stress_im_per_contract`/`stress_mm_per_contract`
are per contract. Production replaces the file/static inputs with
`--underlying-url` and `--quotes-url`; the pricer verifies every contract against the ledger before
publishing a checkpoint. A rewritten contract file is reloaded at the next tick (and re-verified
against the ledger), so a new strike can be added without a pricer restart. `--risk-policy-file`
optionally publishes the replicated `OptionRiskPolicy` (5× standard / 8× market maker, stress and
freshness fields) before the first checkpoint; `--risk-max-age-ms` controls the refresh half-life.
The pricer starts its HTTP listener immediately: `/health` is always 200 (liveness; it reports
`starting`, `ok` or `degraded`), while `/ready` is 503 only until the first snapshot or after the
bounded last-good cache grace expires. Ledger contract verification, epoch discovery (one batched
`contracts`/`contract_risks` read) and risk-policy publication retry in the background with
bounded backoff, so a rolling or temporarily unavailable ledger/index source does not kill the pod
or make the BFF lose its chain read model. When a source refresh fails, the last-good snapshot is
kept and served with `healthy: false`, `degraded: true`, `sourceError` and the original `tsMs`
(`/ready` stays 200 for `--degraded-max-age-ms`, default 300000 ms, then turns 503; `/health`
stays 200 and chain/mark remain available as degraded). HTTP source fetches use
`--source-timeout-ms` (default 3000), `--source-retries` (default 1) and
`--source-retry-delay-ms` (default 150); quote sources that fail are skipped when another
file/URL source supplies quotes. Contract reloads parse the same bytes they hash, so an unchanged
tick period never re-verifies or increments `contract_reloads`; a changed file is verified once
and a rejected reload backs off 500 ms → 10 s (`contract_reload_errors`). Metrics add
`source_recoveries`, `contract_reload_errors`, `last_attempt_ms`, `last_success_ms`,
`snapshot_age_ms`, `source_error`/`sourceError` and `nats_connected`; repeated snapshot-refresh
warnings are throttled per error class. The `options-risk` worker likewise aggregates missing-mark
and other contract failures into one warning per error class per 60 s and reports
`suppressed_errors` in its stats. The quickstart index-feed sidecar writes a seed
fallback snapshot and a `feed-heartbeat` file before any external HTTP call, refreshes the
heartbeat on an independent thread, and leaves the previous market files' `tsMs` untouched while
upstream is down so the pricer can age them out and report degraded; `scripts/options-qqq-feed.py`
returns the real `underlying`/quote timestamps and keeps `/health` 200 while `/ready` reflects
freshness.

For the lab, `scripts/options-qqq-feed.py` serves real (delayed) Nasdaq QQQ
option quotes and the QQQ spot price on `/quotes` and `/underlying`, and
`k8s_control_plane/deploy/options-qqq-pricer.yaml` deploys that feed plus the
pricer. The pricer publishes the replicated risk policy and checkpoint (per-share
marks/IV, per-contract stress), so ledger margin quotes use live data; omit
`--ledger-addr`/`--risk-policy-file` for a read-only chain viewer. The pricer is
wired into the order BFF through each options target's `optionsPricerAddr`.

Run the expiry and risk-close workers. Both binaries accept a repeated `--contract` list and drive
the contracts in one process; `options-expiry` additionally accepts `--contracts-file` with
per-contract terms. `options-expiry` also re-reads the ledger contract catalog every 30 s and
adopts any near/past-cutoff (or already halted/settling) contract missing from its rendered config,
reusing the first configured contract's timing and settlement sources, so a target/worker rotation
that drops an expired chain cannot leave its orders and settlement behind. The risk worker uses the
replicated policy/checkpoint and never invents a mark; it pages `positions_by_contract`, so each
scan reads only the contract's positions and one shared `--max-decisions` budget is rotated across
contracts:

```bash
options-expiry --ledger-addr 127.0.0.1:7200 --contract 1 --contract 2 \
  --settlement-url https://index-a.example/qqq \
  --settlement-url https://index-b.example/qqq --min-sources 2

options-risk --ledger-addr 127.0.0.1:7200 --contract 1 --contract 2 \
  --interval-ms 1000 --max-decisions 32
```

For a chain, run one supervisor. The supervisor re-reads the list, starts/stops at most
`--max-starts-per-tick`/`--max-stops-per-tick` children (default 8) per reconcile tick, restarts a
failed child with 1 s → 30 s backoff, replaces a running child whose binary/args changed, and each
entry may name its own binary. A rendered cell looks like:

```bash
cat >/tmp/workers.json <<'JSON'
{"workers":[
  {"name":"dispatcher","binary":"/usr/local/bin/options-dispatcher","args":["--ledger-addr","127.0.0.1:7200","--targets","/etc/options/targets.json"]},
  {"name":"risk-0","binary":"/usr/local/bin/options-risk","args":["--ledger-addr","127.0.0.1:7200","--contract","1","--contract","2"]},
  {"name":"expiry-0-<hash>","binary":"/usr/local/bin/options-expiry","args":["--ledger-addr","127.0.0.1:7200","--contracts-file","/etc/options/expiry-0.json"]}
]}
JSON

options-worker-supervisor --config /tmp/workers.json \
  --supervisor-addr 0.0.0.0:9090
```

`GET /health`, `GET /ready` and `GET /processes` expose liveness, all-children-running readiness and
the desired/running/rejected child list. The control plane renders one combined pod for the live QQQ
chain (`options-qqq-worker-supervisor`) with one batched expiry child, one batched risk child and the
3 singleton workers; a new strike/date only updates the ConfigMap and the affected child. Each
contract keeps the replicated spec cached for 30 s and drops it on every status write; the risk
child caches the immutable spec and scans every 2 s. The default idle cadence is 1 s
(`workers.pollMs`) instead of 250 ms: the ingestor uses that value as the engine `Events` long-poll
wait, so an event still returns immediately and only idle re-issues slow down. The old 295-child
146-contract pod fell from ~117m to ~50m CPU (60 s cgroup average) after the cadence/spec-cache
change; the batched 5-child layout removes the per-child scheduler/channel cost on top of that. The
expiry supervisor alone moved from ~115m to ~34m and the options ledger from ~131m to ~36m in the
earlier cache pass.

Run the write/apply workers against one engine target:

```bash
options-dispatcher --ledger-addr 127.0.0.1:7200 \
  --engine 1=127.0.0.1:21001=1

options-ingestor --ledger-addr 127.0.0.1:7200 \
  --ingest 1=127.0.0.1:21001=1=1
```

The control plane renders a reloadable `targets.json` and passes `--targets
/etc/options/targets.json` to both workers. They reconcile it on a content hash, so a new daily
date adds a lane without rolling either Deployment; a removed target stops its lane. The operator
annotates the file with a root `catalogRevision`, a `groups` array and per-target `group`, `phase`,
`chainRevision` and `liveRevision` from its `LiveContract` projection; `chainRevision` is the
family revision from `OptionChainExpiry.revision`, and the reload log prints the catalog revision.
`liveRevision` is projection metadata for the BFF/UI; the options dispatcher/ingestor ignore it and
reload on the file content hash/catalog revision.
The dispatcher skips a reload when only the phase/revision annotation changed; the ingestor
re-keys only a lane whose engine/contract mapping changed. The
ingestor also retries a target whose contract has not been bootstrapped yet on every reload tick,
so a slow ledger bootstrap does not strand the date. Generated entries use `engineId: 0`; the
cursor is keyed by `(target, engineId)`, so every target still has an independent cursor.

Move collateral through the spot bridge (defaults: spot ledger `127.0.0.1:7000`, option ledger
`127.0.0.1:7200`, escrow user `u64::MAX`, asset `USDT`):

```bash
options-bridge deposit  --transfer-id 1 --user 7 --amount 1000
options-bridge withdraw --transfer-id 2 --user 7 --amount 100
options-bridge run       # process pending transfers and reconcile
options-bridge reconcile # print one backing report
```

The ledger binary also renders `--init` from `--members id=raft_addr,...` and watches
`--bootstrap-contracts`/`--bootstrap-risk-policy` for the life of the process: the leader submits
missing contracts in batches and re-applies a changed policy without a restart, so the
control plane can start a managed cell without a separate admin call. The policy file uses the
control-plane camelCase shape (`underlying`, `maxLeverageStandard`, `imFloorRate`, ...). Bootstrap
is idempotent: an existing contract is skipped and the policy is applied by the elected leader.

## 🧪 Tests

From `options_ledger/`:

- `cargo test` — 41 library/unit tests plus the integration suites:
  - `pricer.rs`: IV round-trip and Greeks, a ledger `OptionState` margin quote from the pricer
    checkpoint (`IM`/`MM` parity, stale checkpoint blocks new shorts), chain sorting/pagination,
    surfaces, the HTTP source quorum/outlier/staleness path, NATS mark publication, and checkpoint
    retry after a simulated ledger outage.
  - `options_e2e.rs`: single-voter collateral → intent → claim/lease → bind → fill → cancel →
    paged expiry settlement, the risk-close insurance/shortfall waterfall and decision replay,
    snapshot reopen, bootstrap idempotence, idle-dispatcher `AwaitPending` (no write), and
    backup/restore state-digest parity; plus reduce-only side/flip/amend gates, nonzero maker/taker/
    settlement fees with partial and multiple fills, risk-policy caps/open-interest/bridge gates,
    and OTM and no-position expiry.
  - `workers.rs`: expiry close-only → halt/cancel → settlement across a worker restart,
    `adminClose` atomic order expiry/position settlement/hold release/delist, discovery of an
    unconfigured expired contract and its working-order cleanup, dispatcher terminal cleanup
    after a target is removed while submit/cancel outboxes are pending, the risk worker's
    stale-mark skip, bounded health sweep and one-shot forced close, delisting, a stale/failed
    source leaving the contract unsettled without inventing a price, and adoption of another
    replica's settlement.
  - `options_pipeline.rs`: a real match engine, dispatcher and ingestor turn option intents into
    positions, amend through the engine (the ingestor confirms and binds the `Amended` sequence),
    release holds on cancel, and settle at expiry; a post-only engine rejection reaches
    `RejectOptionOrder` and releases its hold, a superseded amend is idempotent after a fill, an
    expired ingestor cursor moves the target close-only and `open-target` resumes the halted
    ingestor without a restart, and a cancel after an acknowledged amend still retires the amended
    engine order when no ingestor applies the `Amended` event.
  - `options_ha.rs`: three-voter leader kill and one-to-three voter growth with the leader-aware
    client, replicated claims and `SubmitBatch`, a real pending-outbox claim after failover, a
    late learner installing the purged-log snapshot, quorum-loss fail-closed writes, and an
    isolated leader's uncommitted tail reverting when it rejoins.
  - `options_bridge.rs`: deposit/withdraw exactly-once, crash recovery after each spot leg,
    reconciliation and the under-backed risk gate.
  - `status.rs`: `/health`, `/ready`, `/metrics`, the read-only `/console/` pages and the real-binary
    SIGTERM drain.
- `cargo fmt --all -- --check`
- `cargo clippy --all-targets -- -D warnings`
- `cargo bench --features bench-support --bench positions` — 100k/1M-position acceptance bench
  (`OPTIONS_BENCH_POSITIONS=100000` for the smaller run); results and method are in the
  [acceptance table](../docs/options/OPTIONS_LEDGER_ACCEPTANCE.md).

The gRPC API uses zero-copy `Bytes` protobuf envelopes and a bounded pooled postcard buffer path
through `matchengine-ledger-kit` (wire v3/snapshot v5 unchanged); `RAFT_CORE_WORKERS` optionally
runs OpenRaft on a dedicated runtime (unset/`0` keeps the shared runtime). The #41c measurements
are in [`docs/PERFORMANCE.md`](../docs/PERFORMANCE.md#ledger-zero-copy-codec-buffer-pool-and-dedicated-runtime-41c-2026-12-22).

`options-ledger --status-addr`, the console pages and the real binary SIGTERM path are covered by
`tests/status.rs`.
