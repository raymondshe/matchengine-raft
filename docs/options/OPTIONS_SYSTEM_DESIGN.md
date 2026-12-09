# Options trading system — architecture and V1 design

**Status:** implemented V1 slices, 2026-12-09 (design document). The V1 options ledger slice is implemented in
[`options_ledger/`](../../options_ledger/README.md): contracts/bootstrap, USD collateral and the
spot bridge, risk policy/checkpoint/mark, premium and stress-IM reservation, the intent/outbox with
dispatcher and ingestor, signed positions and paged expiry settlement. The off-ledger pricer/risk
service (`options-pricer`) is implemented as well: Black-Scholes marks, IV/Greeks, the stress
checkpoint, source guards, NATS mark view and the HTTP chain/surface read model. The order-entry
BFF and its Binance-compatible `/eapi/v1` REST subset are implemented as well
(`order_system/src/options_api.rs`, `order_system/src/eapi.rs`): options targets reserve
premium/stress IM through the intent outbox, the dispatcher remains the sole engine writer, and
account/position/margin/chain/order reads are exposed natively and through the compatibility
surface. The `options-expiry` and `options-risk` workers are implemented as well: close-only/expiry
halt and order cancellation, source-quorum settlement price, paged settlement, and the
health-triggered forced close with the insurance/shortfall waterfall. The options control-plane
CRDs and the `OptionLedgerService` cell renderer/API/GUI are implemented (#51a); the family
supervisor's discovery registration/ready gate, dynamic NATS feed and drain/restart behavior
(#51b) and the listing/expiry lifecycle with metrics/alerts (#51c) are landed. The chain-first
terminal is implemented through #52c: windowed 500-strike chain, contract/underlying chart,
WebSocket book/tape with BFF fallback, add-margin/collateral flow, mobile bottom sheet and the
live QQQ/USD walkthrough. The strategy builder/IV surface and the private user-data stream remain
future work.
The product survey and
feature inventory are in [`OPTIONS_SYSTEM_SURVEY.md`](./OPTIONS_SYSTEM_SURVEY.md); this document
turns the recommended shape into components, data contracts, lifecycle flows and acceptance gates.

**Scope:** a centralized, exchange-operated options market on the existing matching-engine,
spot-ledger, market-data, BFF, terminal and Kubernetes control-plane stack.

**Diagram:** [interactive architecture](./options-system-architecture.html) ·
[static SVG](./options-system-architecture.svg)

[![Options system architecture](./options-system-architecture.svg)](./options-system-architecture.html)

---

## 1. V1 decisions

| Decision | V1 shape |
|---|---|
| Exercise / settlement | **European, cash-settled** |
| Underlying | one liquid ETF/fiat underlying first (**QQQ/USD reference example**; crypto underlyings use the same model) |
| Premium / settlement / collateral | the target quote asset: **USD for QQQ/USD**, USDT for crypto (asset fields explicit, not hardcoded) |
| Matching | single-leg central limit order book; price-time priority |
| Contract grouping | **one existing match engine / Raft group per contract**, managed as a family by a supervisor; no multi-book engine state-machine change |
| Market-data discovery | the family supervisor **registers each new contract** with the market-data service; the service adds the feed, WebSocket streams and TDengine history without a restart; trading waits for the feed-ready ack ([design](../MARKET_DATA_DISCOVERY.md)) |
| API surface | **Binance Options-compatible `/eapi/v1`** public/private subset, `/market`/`/public`/`/private` WebSocket streams and native `/options/v1` chain/margin/risk extensions ([design](./OPTIONS_BINANCE_API.md)) |
| Ledger authority | a **separate `options_ledger` Raft group per underlying**; collateral enters through the existing spot bridge pattern |
| Pricing / mark | off-ledger `options-pricer`; IV surface, mark and Greeks; only decisions/checkpoints reach the ledger |
| Expiry | a leader-elected `options-expiry` worker drives cutoff, halt/cancel, settlement-price record, auto-exercise and cash settlement |
| Short-option margin | **stress-based initial/maintenance margin** with policy leverage caps (5× standard / 8× market maker proposed); writers may use margin for selling; long premium paid in full; portfolio/SPAN later ([design](./OPTIONS_MARGIN_AND_LEVERAGE.md)) |
| Contract unit | **100 shares per QQQ/USD contract** (`unit` in contract terms); API quantity is contracts, price is per share |
| Complex flow | CLOB first; RFQ, blocks, combos and auctions are a later service |
| User auth / KYC | postponed with the platform's user-management work; numeric user IDs remain the demo boundary |

**Product non-goals for V1:** American exercise, physical delivery, complex order books, cross-product
portfolio margin, on-chain consensus, and a retail brokerage/KYC stack.

The contract terms, status machine, fee schedule and risk parameters are immutable once a series is
listed; a changed deliverable creates a new contract ID rather than mutating a live contract.

---

## 2. Components

```text
terminal / API
     │ chain + order ticket
     ▼
options BFF ──► options ledger (premium/collateral/positions/outbox)
                     │
                     ├─ contract-family supervisor ──► engine group
                     │                              (start/init/stop; one unchanged
                     │                               match engine per contract)
                     │        └─ register/ready ──► market-data discovery
                     ├─ options dispatcher ──► engine group
                     │                              │
                     │                              ▼
                     └──── options ingestor ◄── ordered fills/lifecycle
                     │
                     ├─ expiry & settlement worker
                     ├─ pricing/risk service
                     ├─ spot collateral bridge
                     └─ async PostgreSQL projection

pricing/risk ──► NATS mark/IV/Greeks ──► market-data service ──► chain WS/history
control plane ──► contracts, expiries, risk policy
```

### 2.1 Contract registry and control plane

The control plane owns immutable reference data and the listing/expiry calendar. Proposed CRDs:

- `OptionUnderlying` — index/underlying identity, quote/settlement assets, index sources.
- `OptionSeries` — underlying, expiry, strike, right, exercise/settlement style, multiplier,
  tick/lot, fee schedule, margin policy, listing status.
- `OptionExpiry` — last trading time, cutoff, settlement window, settlement source/fallback,
  auto-exercise rule, delisting time.
- `OptionsRiskPolicy` — price bands, position/exercise limits, stress parameters and margin tiers.

The control plane writes listing/activation commands to the options ledger (the ledger stores the
contract snapshot used for validation). The engine receives contract specs through the dispatcher;
the ledger remains the reference authority for contract state.

### 2.2 Contract-family supervisor and unchanged engines

The match engine stays **one existing engine process / Raft group per contract**. We do not add a
multi-book state machine, option fields or option-specific matching behavior to the engine in V1.
This keeps changes to `match_engine` rare and independently testable: the options product evolves
in the options ledger, BFF, pricing and settlement layers.

A **contract-family supervisor** is the management process that brings up, initializes, configures,
monitors, restarts and shuts down the group of engines for one `(underlying, expiry)` family:

- `contract_id` maps to an internal engine target/`symbol_id`; strike, expiry, right, multiplier and
  settlement terms remain in the options ledger/control plane, not in the engine schema.
- The supervisor allocates a non-overlapping engine ID, HTTP API port, derived Raft gRPC port
  (`http + 1000` by convention), data directory, instance prefix and `--id-offset`; it rejects
  duplicate IDs/ports/directories before starting anything.
- Lifecycle: create data directories → start the engine process/StatefulSet → initialize the Raft
  group (or add a learner) → apply `ConfigureSymbol` with the tick/lot and asset envelope → wait for
  `/ready` and `/pretrade/status` → publish the contract's market-data registration and wait for
  the feed-ready ack → register the target in the BFF/ledger → serve. Shutdown is a graceful
  SIGTERM/drain followed by a bounded wait; data is retained for restart.
- The supervisor registers the contract before the target is enabled by creating a Kubernetes
  `MarketDataRegistration` CR (stored in etcd, listed read-only by every market-data instance) or,
  on bare metal, by publishing on the NATS discovery bus. The first trade, depth change and bar are
  captured without a market-data rollout. Registration/retirement and the ready gate are in
  [`../MARKET_DATA_DISCOVERY.md`](../MARKET_DATA_DISCOVERY.md).
- Scaling and maintenance reuse the existing membership operations (`AddLearner`,
  `ChangeMembership`, `TransferLeader`) and never mix incompatible engine releases.
- On Kubernetes the existing `SymbolShard`/operator pattern is reused with one engine shard per
  contract and a family label/selector; on bare metal the supervisor is a standalone binary with
  explicit command options. The supervisor is **not on the fill path**; the dispatcher writes
  directly to the engine.

Intended supervisor command surface (design-level):

| Option | Purpose |
|---|---|
| `--contract-id`, `--family` | Contract identity and family grouping |
| `--engine-id`, `--id-offset` | Stable engine/Raft ID allocation |
| `--http-addr`, `--data-dir`, `--instance-prefix` | Engine endpoint and durable paths |
| `--voters`, `--init`, `--configure-symbol` | Bootstrap/membership and symbol envelope |
| `--ready-timeout`, `--shutdown-timeout` | Start/drain bounds |
| `--binary`, `--log-dir`, `--metrics-port` | Process control and observability |

Design-level lifecycle commands:

| Command | Behaviour |
|---|---|
| `up --family <id> --contract <id>` | Validate ID/port/directory uniqueness, create paths and start the engine process/StatefulSet |
| `init --voters <n>` | Initialize a new Raft group (or add a learner to an existing group) |
| `configure --symbol <json>` | Apply the tick/lot/asset envelope and wait for the pretrade readiness check |
| `status` | Report process, `/ready`, `/pretrade/status`, membership and target registration |
| `drain` | Stop accepting new orders, let the outbox/ingestor drain, then stop the engine on SIGTERM |
| `down` | Graceful drain/stop; keep the data directory for restart or backup |
| `restart` | Reuse the same ID/dirs, reopen WAL/snapshot and wait for readiness |
| `membership add-learner/change/transfer` | Reuse the existing Raft membership operations without mixing releases |

The trade-off is process count: a chain can create many contracts. V1 accepts one engine per
contract for correctness and isolation; packing multiple contracts into one engine state machine is
a later measured option, not the starting design. The family supervisor can group, label and
operate the processes without changing matching semantics.

### 2.3 Options ledger

A separate `options_ledger` crate/Raft group per underlying, with its own wire and snapshot versions:
premium accounts, collateral, positions by contract, holds, order intents/outbox and the exercise/
settlement state. It reuses the spot/perp ledger patterns — double-entry, exact `Fixed`, idempotent
commands, claim/lease dispatcher, ordered event ingest, snapshots and backup digests — but not their
schemas or release trains.

Collateral enters from the spot ledger through an idempotent bridge (the quote asset escrow →
options collateral; USD for QQQ/USD). Perp collateral can be added later through the same
bridge/aggregator contract. The options ledger is the authority for premium, collateral, positions
and settlement, never the engine or PostgreSQL.

### 2.4 Dispatcher and ingestor

- The BFF creates a durable `PlaceOptionIntent`/cancel/amend; the ledger reserves premium/collateral
  and writes the outbox record in the same entry.
- `options-dispatcher` claims outbox records under a replicated lease, groups a page by engine
  target, and is the **sole engine writer**. It coalesces orders into one engine `Batch` and
  binds/rejects the result in one ledger `Batch`.
- `options-ingestor` consumes ordered engine fills/lifecycle events once per engine stream, resolves
  sequence→contract→ledger order, and applies one idempotent `ApplyOptionEvents` page per cell.
- A sequence→cell router is added only when the options ledger is user-range sharded.

### 2.5 Pricing, volatility and risk

`options-pricer` is an implemented off-ledger service ([`options_ledger/`](../../options_ledger/README.md)):

- consumes underlying/index quotes, forward/rate/dividend inputs and current option quotes;
- computes bid/ask IV, a per-expiry/right surface, fair/mark premiums and Greeks;
- publishes a latest-value NATS view and a chain read model;
- applies source quorum, outlier, staleness and deviation guards;
- writes only coarse checkpoints or decision evidence to the ledger.

**Writers may post margin instead of the full option notional.** Long options are paid in full.
Short puts may instead be cash-secured by posting the strike notional; short calls require margin
(a quote-asset-only naked call is not riskless). For a margin short, with
`N = max(S,K) × multiplier × contracts`, the initial margin is

```text
IM = max(1.10 × worst stress loss, 10% × N, N / leverage_cap)
MM = max(0.80 × worst stress loss, 8% × N)
```

where the QQQ/USD example moves spot ±20% and implied volatility +10 points (crypto profiles may
use wider stress). The leverage cap is a policy ceiling (proposed 5× standard, 8× approved market
maker); the stress requirement usually binds first, so effective leverage is 5× at the standard cap
and about 5.3× at the 8× cap for at-the-money QQQ/USD options; deep out-of-the-money strikes can
reach the cap. Premium is **not**
the margin base: a cheap out-of-the-money option would otherwise imply extreme leverage.

V1 uses one quote-asset margin account per underlying (USD for QQQ/USD) and sums per-position
requirements; it does not net spreads or count long-option value as collateral. The `options-risk` worker computes the stress
values off-ledger and submits a bounded replicated mark/IV/stress checkpoint; the ledger applies
the policy floors/caps with integer arithmetic and remains deterministic. A stale checkpoint blocks
new risk. Health is
`margin_equity / MM`; close-only starts at 1.25 and liquidation at 1.00. Liquidation uses a
reduce-only IOC/auction (risk infrastructure, not the later product RFQ service), then an
insurance-pool backstop; the full model, worked examples, ledger commands and failure cases are in
[`OPTIONS_MARGIN_AND_LEVERAGE.md`](./OPTIONS_MARGIN_AND_LEVERAGE.md). Portfolio/SPAN margin is a
later aggregator.

### 2.6 Expiry and settlement worker

A leader-elected `options-expiry` worker drives a replicated, idempotent sequence:

1. cutoff/close-only announcement;
2. halt and cancel open orders;
3. obtain the settlement price under the published window/quorum rule and record exact evidence;
4. determine ITM (`call: max(0, settlement − strike)`, `put: max(0, strike − settlement)`);
5. auto-exercise ITM longs and cash-settle against the clearing account;
6. post exercise/settlement fees, debit short ITM settlement from held/available (insurance covers
   any residual), release short collateral and close positions;
7. mark the contract settled and delist it.

Every step is a ledger command/decision with a deterministic key, so a restart cannot double-settle.
A missing settlement source blocks settlement and alerts; it never invents a price.

### 2.7 Market data and chain

**New contracts must not require a market-data restart.** The family supervisor registers every
contract — in Kubernetes by creating a `MarketDataRegistration` CR (etcd-backed, read through the
API server), on bare metal on the NATS discovery bus — before enabling it for trading. Each
market-data instance reconciles the registration, creates the symbol runtime, subscribes to its
feed prefix/stream range, exposes its WebSocket streams and (if it wins the per-symbol history
Lease) creates the TDengine child tables and bar writer. The service acknowledges `ready` after
the first reset snapshot and a history-writer Lease; the supervisor only then enables the
ledger/BFF target. Retirement stops
the live feed but keeps the contract's history queryable. Static `--symbol` configuration remains
the bootstrap path. The full protocol, validation, failure model and gates are in
[`../MARKET_DATA_DISCOVERY.md`](../MARKET_DATA_DISCOVERY.md). The registration is the options
feed slice of the proposed normalized live-contract billboard
([`../CONTRACT_BILLBOARD.md`](../CONTRACT_BILLBOARD.md)); the billboard adds the common
terms/engine/ledger/risk/grouping/phase/settlement view and a monotonic revision gate while the
registration document remains the feed contract.

The option-aware schema and read model add:

- chain snapshots by underlying/expiry, sorted by strike, with BBO, last, mark, IV, Greeks, open
  interest and volume;
- per-contract streams reusing the existing WebSocket/Aeron/NATS hub;
- underlying index and settlement/expiry calendar;
- TDengine history for option trades/bars and mark/IV snapshots;
- bounded, paginated chain reads; no full-chain clone per poll.

### 2.8 BFF and terminal

The shared order BFF and terminal implement an options target and chain-aware ticket
(2026-12-09); the full target contract is:

- chain/expiry/strike/right selection, premium and payoff preview, Greeks;
- a Sell/Write mode with cash-secured or margin writing, requested/effective leverage, initial and
  maintenance margin, max contracts and post-trade health;
- Binance Options-compatible private REST (`/eapi/v1`) and user-data WebSocket (`/private/stream`)
  for account, positions, orders, trades and listenKey; public market data is served by the
  market-data service under the same `/eapi/v1` paths and `/market`/`/public` streams;
- native `/options/v1/chain`, `/options/v1/margin/quote` and `/options/v1/risk` reads for the
  chain, leverage quote and health views;
- ledger-only placement with the durable `202` handoff;
- positions, orders, exercise history, margin/health/liquidation status and expiry status;
- wallet/collateral bridge, add-margin/reduce-leverage actions and a risk panel;
- no per-client full-chain read.

The Binance-referenced UI is **chain-first**: underlying/expiry/filter strip, a two-sided call/put
chain with an ATM marker, a right-side contract and margin ticket (IM/MM/leverage/health/payoff),
and positions/orders/history tabs. The detailed layout, interactions, states and responsive rules
are in [`OPTIONS_TRADING_UI.md`](./OPTIONS_TRADING_UI.md); the interactive prototype is
[`options-terminal-wireframe.html`](./options-terminal-wireframe.html).

### 2.9 Projection, backup and observability

PostgreSQL remains an asynchronous projection for history/reconciliation, never the hot-path
authority. Engine and options ledger keep their own WAL/snapshot/backup digests. Metrics cover
mark/IV freshness, surface fit failures, initial/maintenance margin, leverage/health, margin calls,
expiry phases, settlement discrepancies and outbox lag.

---

## 3. Data model

### 3.1 Contract terms

```text
OptionContract {
  contract_id, underlying_id, quote_asset, settlement_asset, premium_asset,
  expiry_ts, last_trade_ts, settlement_ts,
  strike, right (Call|Put), exercise_style, settlement_style,
  contract_multiplier, price_tick, quantity_lot, min_order, max_order,
  auto_exercise_rule, price_band, max_position, max_exercise,
  fee_schedule_id, margin_policy_id,
  status (Draft|Listed|Trading|CloseOnly|ExpiryHalt|Settling|Settled|Delisted),
  created_seq, updated_seq
}
```

### 3.2 Options-ledger state

```text
OptionAccount(user, asset) -> available / held
OptionPosition(user, contract) -> long/short, contracts, premium cost basis,
                                  mark, unrealized/realized PnL, collateral hold,
                                  margin mode, requested/effective leverage,
                                  im_per_contract, mm_per_contract, health, risk_epoch
OptionMarginAccount(user, underlying, asset) -> margin_tier, im_total, mm_total, margin_equity,
                                          health, free_margin
OptionRiskCheckpoint(underlying, epoch, marks[contract], ts)
OptionInsurancePool(asset) -> balance
OptionHold(user, asset, contract/order) -> remaining
OptionIntent / OptionOutbox -> submit/cancel/amend, engine_sequence, contract_id, state
OptionExercise(contract, user, contracts, decision_id, settlement_price, state)
OptionSettlement(contract, epoch, price, evidence, exercise/settlement batch)
OptionRiskDecision(decision_id, account/position_seq, mark/IV/Greeks/epoch, action)
```

Invariants: every asset's postings sum to zero; premium/collateral and holds are non-negative;
positions reconcile with orders/fills; every short position has a current IM/MM and a valid risk
epoch; exercise/settlement batches are idempotent and complete; a settled contract cannot receive
new risk; a liquidation/settlement shortfall is covered by the insurance pool, never a negative
user balance.

### 3.3 Read models

```text
OptionChainSnapshot(underlying, expiry) -> strikes/rights, BBO, last, mark, IV, Greeks, OI, volume
OptionVolSurface(underlying, expiry) -> strike/right IVs and fit diagnostics
OptionMarkView(contract) -> mark, IV, Greeks, underlying, timestamp, staleness
OptionMarginView(user, underlying) -> free margin, IM/MM, health, effective leverage, positions
OptionLiquidationView(user, underlying) -> health, stress loss, indicative price/auction state
OptionExpiryCalendar -> cutoff, halt, settlement, delisting
```

---

## 4. Lifecycle flows

### 4.1 Place, fill and cancel

1. BFF validates user/contract and submits `PlaceOptionIntent`.
2. A buy reserves the premium and fees; a sell/write reserves stress-based initial margin from free
   margin (cash-secured puts reserve the strike notional), then writes the intent + outbox.
3. Dispatcher claims the outbox, submits the engine batch and binds the engine sequence.
4. Ingestor reads ordered fills, applies `ApplyOptionEvents`; premium and positions settle atomically.
5. Cancel/amend follows the same outbox; a terminal event releases the remaining hold; amend confirms
   its delta only after the engine event.

### 4.2 Pricing and mark

1. Pricer consumes underlying/index and quotes, builds the surface and computes marks/Greeks.
2. It publishes the latest view over NATS and serves an HTTP fallback.
3. Market data builds chain snapshots and WS streams from the view and engine feed.
4. Ledger decisions that need a mark carry `(decision_id, mark_epoch, mark, evidence)`; a stale epoch
   is rejected and recomputed. Marks are not replicated tick streams.

### 4.3 Expiry and cash settlement

The expiry worker follows §2.6. The settlement record is immutable and replayable; the clearing
account makes cash settlement zero-sum without bilateral assignment pairing. A restart after any
step continues from the last committed phase; the final state is idempotent.

### 4.4 Margin call and risk close

The risk worker recomputes mark-to-market margin and health from the latest replicated checkpoint,
scans positions in bounded pages and records a decision. A breached account enters close-only at
health ≤ 1.25; at health ≤ 1 `options-risk` proposes a deterministic `LiquidateOptionPosition`
backstop decision. The ledger releases margin, pays from available collateral, draws the insurance
pool and records any shortfall; it never leaves a negative user balance. A missing/stale mark
blocks new risk-increasing entry and liquidation decisions, while cancels and reductions remain
allowed. Reduce-only IOC/auction before the backstop is a later risk-infrastructure refinement.
The detailed waterfall, expiry pin handling and insurance accounting are in
[`OPTIONS_MARGIN_AND_LEVERAGE.md`](./OPTIONS_MARGIN_AND_LEVERAGE.md).

### 4.5 Collateral bridge

The existing bridge pattern moves the quote asset (USD for QQQ/USD; USDT for crypto) from the spot
ledger to the options ledger (and back). Both legs are idempotent by transfer ID; the bridge
reconciles spot escrow against options liabilities.
Perp collateral is a later aggregator input, not a second options authority.

### 4.6 Listing, discovery and first trade

1. The control plane creates the immutable series and expiry record and allocates the contract,
   `symbol_id`, engine target and feed coordinates.
2. The family supervisor starts or reuses the engine group, applies `ConfigureSymbol`, and
   publishes the contract's registration document (symbol, feed prefix/base, wire version, contract
   metadata) on the discovery bus. It keeps heartbeating.
3. Every market-data instance validates the document, adds the symbol runtime, subscribes to the
   feed and publishes `ready` once the reset snapshot is accepted and a history writer owns the
   per-symbol Lease. A read-only instance reports `history_ready: false`.
4. The supervisor waits for a `ready` with `history_ready: true` within a bounded timeout, then
   enables the target in the options ledger/BFF. A timeout leaves the contract disabled and raises an alert; it never starts
   trading with no market-data capture.
5. Orders flow through the normal intent/outbox path. Trades, depth, BBO and bars stream from the
   first fill without a market-data restart.
6. At expiry/settlement the supervisor publishes `retire`, waits for the live feed to drain, and
   stops the engine; TDengine history and the chain's settled record remain queryable.

If an operator explicitly overrides the ready gate, the service starts at the first observed frame
and records a history-start boundary; it does not fabricate earlier data.

---

## 5. APIs and read paths

- Options ledger gRPC: `PlaceOptionIntent`, `CancelOptionIntent`, `AmendOptionIntent`,
  `ApplyOptionEvents`, `SettleExpiryBatch`, `TriggerExercise`, `GetOptionAccount`,
  `GetOptionPositions`, `GetOptionOrder`, `GetExpiryStatus`, `ClaimOutbox`,
  `SetOptionRiskPolicy`, `SetOptionRiskCheckpoint`, `QuoteOptionMargin`, `AdjustOptionMargin`,
  `LiquidateOptionPosition`, `FundOptionInsurance`.
- Match engine: unchanged for V1; one engine per contract. The family supervisor/control plane
  owns lifecycle, IDs, ports and membership; the BFF maps `contract_id` to the engine target.
- BFF HTTP: Binance-compatible private `/eapi/v1` (marginAccount, position, order, open/history,
  userTrades, commission, exerciseRecord, listenKey) plus native `/options/v1` chain, margin quote
  and risk reads; a ledger-only placement returns HTTP `200` with the Binance-shaped order and adds
  the internal `intentId`/`202` intent status URL for native follow-up. Public `/eapi/v1` market
  data and the `/market`/`/public` streams are served by the market-data service.
- Control plane: `OptionUnderlying`, `OptionSeries`, `OptionExpiry`, `OptionsRiskPolicy` CRDs and
  manager/API views.

The complete endpoint map, authentication/signature rules, request/response schemas, WebSocket
streams, user-data events, error codes, rate limits and compatibility deviations are in
[`OPTIONS_BINANCE_API.md`](./OPTIONS_BINANCE_API.md).

All read paths obey the #43b discipline: bounded pages, explicit cursors and no full-chain clone.

---

## 6. Failure, recovery and release boundaries

| Failure | Behaviour |
|---|---|
| Engine voter/leader loss | Existing Raft recovery; the ledger outbox retries idempotent writes. |
| Options ledger voter/leader loss | Ledger quorum continues; dispatcher leases and idempotent keys prevent duplicate binds/settlements. |
| Duplicate fill / replay | `(engine_id, log_index, ordinal)` dedupe; positions/premium unchanged. |
| Stale/missing mark | Risk/mark-dependent actions reject; risk-increasing entry blocks; alert. |
| Settlement source unavailable | Expiry halts/retries; no invented price; no exercise posted. |
| Expiry worker crash | Resume from the committed phase; every phase is keyed and idempotent. |
| Bridge partial failure | Durable transfer table + reconciliation; one leg retries without double credit. |
| Projection lag | Trading continues; projector catches up; lag/last-checkpoint alerts. |
| Contract/listing change | Immutable contract row; a changed deliverable gets a new contract ID. |
| Market-data discovery missed | Heartbeats + periodic probe recover the registration; a new contract's target stays disabled until `ready`; existing contracts keep trading. |
| Duplicate/conflicting registration | The second document is quarantined with a reason; no partial symbol runtime or feed switch; alert. |
| Market-data restart | Probe/heartbeat rebuilds the symbol set; history writer Lease re-elected; the engine reset snapshot repairs depth; bars replay from the spool. |
| Contract retirement | Live feed stops after drain; history remains queryable; a re-list uses a new contract ID/generation. |
| Stale/missing risk checkpoint | New short/margin-increasing orders reject with `risk_stale`; paid-in-full buys, cancels and reduce-only orders remain available; alert. |
| Short liquidation unfilled | Reduce-only IOC, then auction, then backstop at the bankruptcy price; the insurance pool absorbs the shortfall; no negative user balance. |
| Expiry shortfall | Debit `held`, then `available`, then the insurance pool; record the shortfall and alert. |

The match-engine groups (one per contract) and the options ledger are **separate Raft groups and
release trains**. A wire/snapshot change requires every voter in that product group to upgrade
together; there is no mixed-version rolling upgrade. The control plane/family supervisor rolls one
pod at a time only within a compatible release.

---

## 7. Phased plan and acceptance gates

The ledger slice (phase 4) is already implemented; the remaining phases are tracked as ranked
vertical slices `#47`–`#52` in [`TODO.md`](../../TODO.md). Numbers below are the logical dependency
order, not the current working ranks.

1. **Contract model/reference data (implemented, 2026-12-09)** — `OptionUnderlying`,
   `OptionExpiry`, `OptionSeries` and `OptionsRiskPolicy` carry the contract terms; the ledger
   bootstrap loads and validates them. The operator writes the listing calendar
   (`Trading → CloseOnly → Expired → Settling → Settled → Delisted`) and the cell status mirrors
   each contract phase. Gate: create/load/settle a contract; invalid terms rejected; replay
   identical.
2. **Contract-family supervisor (implemented, 2026-12-09)** — the control plane resolves each
   `OptionSeries` to one dedicated `TradingSymbol`/`SymbolShard`, rejects duplicate
   contract/target/series and non-dedicated shards, renders the options cell/workers and
   bootstraps the contract/risk policy. The operator uses the existing shard lifecycle for engine
   init/`ConfigureSymbol`/readiness/drain, derives one `MarketDataRegistration` per contract,
   keeps discovery-only services running, observes their live `/ready` symbol map (so a service
   with no static symbol list reports `Ready` once the discovered contract is live), gates cell
   `Ready` on the market-data `/ready` symbol acknowledgement and supports an explicit shard NATS
   prefix for dynamically registered symbols.
   Gate: start/stop/restart a family with unique IDs/ports; registration + ready ack; graceful
   SIGTERM; matching smoke tests pass with no engine code change.
3. **Market-data discovery** — register/retire protocol, dynamic symbol runtime, feed/WS catalogue,
   history child tables and writer Lease, ready ack and quarantine. Gate: add a contract without a
   restart; first trade/depth/bar captured; service restart rediscovers; retire keeps history.
4. **Options ledger** — premium/collateral accounts, positions, intents/outbox, dispatcher/ingestor.
   Gate: buy/sell premium, short collateral, partial fills, restart/retry idempotency, zero-sum.
5. **Pricing/mark/chain (implemented, 2026-12-09)** — `options-pricer`: Black-Scholes/IV/Greeks,
   stress checkpoint, surface, bounded `/v1/chain`, NATS mark view. Gate: IV round-trip,
   mark/Greek consistency, chain paging/allocation cap and the stale-risk short block are covered
   by pricing/risk unit tests and `tests/pricer.rs`.
6. **Expiry/cash settlement (implemented, 2026-12-09)** — `options-expiry`: cutoff/close-only,
   halt/cancel, source-quorum settlement price, settlement record, auto-exercise, cash postings and
   optional delisting. Gate: ITM/OTM, exact payoff, zero-sum, restart at every phase and no double
   settlement are covered by `tests/workers.rs` and the ledger settlement tests.
7. **Margin/leverage/risk (implemented, 2026-12-09)** — stress IM/MM, 5×/8× policy caps,
   quote/apply parity, mark-to-market account health, close-only at 1.25, forced close at 1.00 and
   the insurance/shortfall waterfall. `options-risk` proposes deterministic
   `LiquidateOptionPosition` decisions. Gate: stress tables, leverage caps, health 1.25/1.00,
   liquidation waterfall, expiry pin/shortfall, decision replay and zero-sum are covered by
   `tests/workers.rs`, `options_e2e` and the ledger unit tests.
8. **BFF/terminal/control plane** — the options BFF, native `/options/v1`, the Binance-compatible
   `/eapi/v1` **REST** surface and the chain-first terminal (#52a–#52c) are implemented
   (2026-12-09); the signed REST smoke suite, rejected-amend hold conservation, the 500-strike
   long-task check and the live QQQ/USD walkthrough pass. Remaining: the strategy builder/IV
   surface, the private `/private/stream` user-data WS and the public `/market`/`/public`
   stream aliases. Gate: end-to-end demo, SDK smoke, operator listing/expiry,
   backup/restore drill.
9. **Later** — portfolio-margin aggregator, RFQ/block, combos/auctions, American/physical if needed.

---

## 8. Open decisions before implementation

1. **Contract unit/multiplier and strike spacing** for the QQQ/USD V1 series: 100 shares per
   contract, strike interval and tick/lot.
2. **Listing cadence and expiry cycle** (daily/weekly/monthly; number of strikes per expiry).
3. **Settlement index** — exact sources, quorum, observation window and fallback; publish the rule.
4. **Fee schedule** — premium maker/taker, exercise and settlement fees; fee asset and rounding.
5. **Margin and leverage parameters** — stress ranges, IM/MM floors and buffers, 5×/8× caps,
   account-level vs isolated margin, liquidation IOC/auction/backstop and insurance funding.
6. **Options-ledger sharding** — one per underlying first; user-range cells later; cell-map contract.
7. **Market-maker program** — quoting obligations, protections, rebates and mass-cancel policy.
8. **Cross-product collateral** — aggregator inputs and priority between spot, perp and options.
9. **Regulatory/product eligibility** — jurisdiction and KYC remain with the user-management work.
10. **Pricing model details** — forward/rate/dividend inputs, surface fit and arbitrage checks.
11. **Engine packing** — V1 starts one unchanged engine per contract; measure whether a future
    family-packed engine is worth the matching-state change. The default is not to change
    `match_engine` for V1.
12. **Discovery transport and ready quorum** — NATS announcements with a probe (recommended) or a
    Kubernetes CR watch; whether a contract needs one `ready` ack or all market-data replicas.
13. **Dynamic history writer** — the global terminal service or a per-symbol fast service owns the
    new contract's TDengine writer; the per-symbol Lease makes either safe.
14. **Pre-discovery backfill** — whether a late subscriber can replay trades from the engine event
    log; not required if the register-before-trading gate is enforced.

---

## 9. References

- [`OPTIONS_SYSTEM_SURVEY.md`](./OPTIONS_SYSTEM_SURVEY.md) — market survey, feature inventory,
  design principles and O1–O12.
- [`../SHARED_COMPONENTS.md`](../SHARED_COMPONENTS.md) — shared platform components.
- [`../perp/PERPETUAL_DESIGN.md`](../perp/PERPETUAL_DESIGN.md),
  [`../perp/LIQUIDATION_AND_FUNDING.md`](../perp/LIQUIDATION_AND_FUNDING.md) — separate-ledger,
  mark, risk, outbox and settlement patterns.
- [`../spot/IN_MEMORY_ASSET_MANAGEMENT.md`](../spot/IN_MEMORY_ASSET_MANAGEMENT.md),
  [`../spot/FEE_DEDUCTION.md`](../spot/FEE_DEDUCTION.md) — ledger, holds and fee semantics.
- [`../ORDER_TYPES_V11.md`](../ORDER_TYPES_V11.md), [`../MATCH_RESULTS.md`](../MATCH_RESULTS.md) —
  matching and event contracts.
- [`OPTIONS_BINANCE_API.md`](./OPTIONS_BINANCE_API.md) — Binance-compatible `/eapi/v1` REST,
  `/market`/`/public`/`/private` WebSocket streams, auth, errors, rate limits and native extensions.
- [`OPTIONS_MARGIN_AND_LEVERAGE.md`](./OPTIONS_MARGIN_AND_LEVERAGE.md) — writer margin modes,
  stress IM/MM, leverage caps, worked examples, liquidation/insurance and ledger commands.
- [`../MARKET_DATA_DISCOVERY.md`](../MARKET_DATA_DISCOVERY.md) — dynamic new-engine/contract
  registration, symbol runtime, history writer and ready gate.
- [`../MARKET_DATA_PLAN.md`](../MARKET_DATA_PLAN.md),
  [`../MARKET_DATA_WEBSOCKET.md`](../MARKET_DATA_WEBSOCKET.md),
  [`../HISTORICAL_BARS.md`](../HISTORICAL_BARS.md) — market-data and history reuse.
- [`../KUBERNETES_CONTROL_PLANE.md`](../KUBERNETES_CONTROL_PLANE.md) — CRDs, renderer and operator.
