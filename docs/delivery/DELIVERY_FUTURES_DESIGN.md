# Delivery futures architecture and V1 design

> **Status (2026-12-22): V1 implemented end to end in the OrbStack lab.** The
> [`delivery_ledger/`](../../delivery_ledger/README.md) crate ships the inverse ledger **and** all
> worker binaries (wire **v1** / snapshot **v1**, `MRDLVSNAP`); `order_system/` adds
> `Product::Delivery` and `/delivery/v1`; `trading_terminal/` adds the Delivery page; and
> `k8s_control_plane/` manages `DeliveryLedgerService` cells, worker supervisors and `OrderSystem`
> delivery targets. The opt-in quarterly listing/rollover planner, delivery
> `LiveContract`/`MarketDataRegistration` projections and `backup --kind delivery-ledger` landed
> 2026-12-22; SMA-basis/multi-venue index refinement, `/dapi/v1` compatibility and
> scale/failure-drill hardening remain planned (see
> [`README.md`](./README.md#current-implementation)). This document remains the owning
> architecture record. Product mechanics and the Binance comparison are in
> [`DELIVERY_FUTURES_SURVEY.md`](./DELIVERY_FUTURES_SURVEY.md); source-code reuse is in
> [`DELIVERY_FUTURES_REUSE_MAP.md`](./DELIVERY_FUTURES_REUSE_MAP.md). Existing contracts remain
> authoritative for spot, perpetual and options; this proposal does not change them.

## 1. Scope, V1 decisions and non-goals

### 1.1 V1 scope

- **Product:** inverse (coin-margined), USD-quoted, cash-settled quarterly delivery futures modelled
  on Binance COIN-M `BTCUSD_QUARTER` / `BTCUSD_YYMMDD`.
- **Contracts:** one live **current quarter** and one **next quarter** per collateral coin; expiry
  last Friday of March/June/September/December at 08:00 UTC. `BTCUSD_QUARTER` resolves to the
  current quarter; canonical API symbols are dated (`BTCUSD_260327`).
- **Contract unit:** integer contracts; USD multiplier `M` per contract (BTC/ETH 100, altcoins 10);
  tick/step and min/max order/position per contract; one engine target/symbol per contract.
- **Collateral/settlement:** base coin (BTC/ETH/BNB/XRP/SOL/etc.) only; spot bridge moves base coin
  into the delivery ledger; fees, margin, PnL, insurance and settlement are in base coin.
- **Margin V1:** isolated per `(user, contract)`, one-way net position, tiered leverage with
  base-coin notional brackets and tax-bracket maintenance amount; base-coin collateral accounts and
  holds; reduce-only with sibling-volume reservation.
- **Mark/settlement:** `delivery-mark` index/mark service with `--live` Binance spot quotes;
  live fetch failures publish an unhealthy error view and are never checkpointed, and `mockIndex`
  is used only in offline mode without `--live`. Rolling 1,800-sample/30-minute settlement mean
  and `/v1/settlement`. V1 publishes `mark = index` with funding/basis fields zero; 30-second SMA
  basis and multi-venue USD index aggregation remain planned refinements.
- **Lifecycle:** Listed → Trading → CloseOnly (T-10m) → ExpiryHalt/cancel → Settling (paged,
  immutable price record) → Settled → Delisted; current/next-quarter contracts are static by
  default or materialized by the opt-in operator quarterly listing/rollover planner
  (`spec.listing`).
- **Order path:** BFF reserves base-coin hold via `PlaceDeliveryIntent`; `delivery-dispatcher` is
  the sole engine writer; `delivery-ingestor`/router applies ordered fills; engine order fee rates
  are zero and the ledger computes base-coin fees; V1 supports limit/market (GTC/IOC/FOK),
  reduce-only, amend/cancel, and mark-price TP/SL conditionals.
- **Risk:** inverse liquidation/bankruptcy math; adapted perp auction (IOC + engine ADL
  counterparties + insurance backstop) and insurance/ADL/socialized-loss waterfall; liquidator stops
  proposing in `ExpiryHalt`; settlement closes residual positions at the settlement price.
- **Platform:** one `DeliveryLedgerService` cell per collateral coin; one packed supervisor engine
  shard per coin/capacity bucket (one single-symbol child per contract per pod); one
  `delivery-worker-supervisor` pod per cell; `LiveContract`/`MarketDataRegistration`; native
  `/delivery/v1` BFF/API and market-data/terminal surfaces.

### 1.2 Non-goals for V1

- Cross margin, hedge mode, portfolio margin, or sharing collateral with a coin-margined perpetual
  or spot wallet (D3/D19 analog; future).
- Physical delivery of base coin; delivery is cash-settled in base coin.
- Funding, funding rate, funding index, or funding sweeps.
- Options-style pricing/IV/Greeks, strike chains, auto-exercise, combos, RFQ, block trades.
- Multi-book engine or changing the match engine; each contract remains one single-symbol engine
  group.
- Full Binance COIN-M API parity in V1 (native `/delivery/v1` first; `/dapi/v1` compatibility is a
  later adapter).
- Post-expiry ADL/socialization across winning positions; V1 settlement uses insurance pool draws
  plus recorded shortfall (see D12/D15).
- User auth/KYC and cross-product user-management work.

### 1.3 Decision records

| ID | Decision | Rationale / consequence |
|---|---|---|
| **D1** | New `delivery_ledger` crate, separate OpenRaft group, wire **v1** / snapshot **v1** (`MRDLVSNAP`), independent release train | Inverse math, base-coin accounting, expiry/status/settlement and no-funding are materially different from perp; product schemas stay local per AGENTS. No mixed-version rolling upgrades; upgrade all delivery voters together or stop the group |
| **D2** | One `DeliveryLedgerService` cell per collateral asset/underlying (e.g., `delivery-btc`) holding current + next quarter contracts | Collateral and insurance are per coin; contracts are few; mirrors options per-underlying and perp multi-market cells. Avoid one StatefulSet per expiry. New CRD means updating CRD counts/docs/`check-docs.py` when implemented |
| **D3** | Isolated, one-way net position in V1; cross/hedge/portfolio deferred | Reuses perp's isolated margin/risk/auction code with inverse formulas; cross margin requires account-level margin/risk aggregation and is a separate product phase |
| **D4** | Base-coin collateral only via the existing idempotent spot bridge; one escrow user per delivery cell | `shared/ledger-kit::bridge` is asset-agnostic; spot `Deposit`/`Withdraw` external-ref namespace already protects the spot wire version. No spot schema change |
| **D5** | Each contract is one single-symbol engine; place current+next contracts in one packed supervisor shard per coin/capacity bucket (dedicated shard fallback) | Reuses the existing supervisor mode/options family grouping; one 3-pod shard runs 2 engine children per pod, zero-restart `processes.json` add/remove on rollover |
| **D6** | Delivery mark = index + 30s SMA basis; final 30 min running index average; settlement = 1,800-sample window mean; configurable index sources; source-quorum fallback for lab/DR | Matches Binance COIN-M formulas; reuses perp-mark aggregation/source guards; no funding reference P2. Prefer USD index sources; USDT proxy is an explicit open decision |
| **D7** | Reuse options phase machine for expiry: close-only T-10m, halt/cancel with grace, immutable settlement price record, paged idempotent settlement, delist/retention | Already tested for daily options; delivery needs same failure/idempotency semantics with inverse settlement math |
| **D8** | Quarterly listing/rollover planner in the existing Lease-elected operator; current + next quarter; deterministic IDs; hot-reload config files/targets; alias `BTCUSD_QUARTER` resolves to current quarter | Borrows options daily-expiry planner (no new controller/pod); quarterly cadence is simpler (two live contracts). Static `contracts` list remains supported for lab/V1 bootstrap |
| **D9** | One `delivery-worker-supervisor` pod per cell (borrow options supervisor) hosting dispatcher, ingestor, bridge, batched expiry, mark and liquidator children; no funding/pricer | Fewer pods and zero-restart worker config changes; supervisor already handles child binaries, batching, rollout batches, backoff, health/ready/processes |
| **D10** | Add `OrderSystemProduct::Delivery` / `Product::Delivery`; new `order_system/src/delivery_flow.rs`; native `/delivery/v1`; optional `/dapi/v1` adapter later | Reuses BFF engine gRPC, routing, freeze/private/rate-limit/load-shed infra; inverse hold/quote/contract gates are new. Keep API scope narrow first |
| **D11** | Inverse math module with checked 18-scale `Fixed`; harmonic entry price; base-coin fees/margin/PnL/liquidation/bankruptcy; liquidation ladder keeps perp ordering with `0` = no-price-liquidation sentinel | Avoids silent errors from reusing linear formulas. `0` sentinel matches perp's `liquidation_price > 0` indexing rule and skips shorts that cannot be liquidated by price |
| **D12** | Settlement user balance never negative; release margin, apply inverse realized PnL, charge settlement fee; draw cell insurance pool for deficits; record `shortfall`; no post-expiry ADL in V1 | Mirrors options settlement's insurance/shortfall invariant; avoids paying/withholding across already-closed winners. Perp ADL/liquidation runs before `ExpiryHalt`; insolvent residual is explicit bad debt |
| **D13** | Copy perp state/snapshot patterns first; add contract status/settlement/retention; consider options COW snapshot only if scale demands | Perp state is battle-tested at 1M positions and 100k liquidation drill; options COW snapshot/background encode is a later optimization if snapshot overlap becomes an issue |
| **D14** | Reuse perp D11 user-range cells and D21 router/posting model; one cell in V1 | Cross-cell fills use per-cell postings/clearing, same as perp; no new routing model. Delivery event/posting types carry contracts and ledger computes base-coin fees |
| **D15** | Reuse `shared/ledger-kit` and `shared/service` directly; copy perp/options modules first; optionally extract worker supervisor and settlement-quorum helpers after delivery stabilizes | Minimizes coupling/release-train risk; shared code only where it is product-agnostic. Do not put product wire/snapshot schemas in shared crates |
| **D16** | Native delivery API/terminal first; Binance COIN-M `/dapi/v1` compatibility later | Options did `/eapi/v1` after native surface; delivery product semantics/expiry fields need a clean native model before compatibility mapping |

## 2. Architecture at a glance

```text
BFF / API / terminal
  ├── spot routes ─────────────────► spot ledger (unchanged)
  ├── perp routes ─────────────────► perp ledger (unchanged)
  ├── options routes ──────────────► options ledger (unchanged)
  └── delivery routes ─────────────► delivery ledger Raft cell (per collateral coin)
                                      ├── accounts/holds (base coin)
                                      ├── contracts + status/expiry calendar
                                      ├── positions/margin/risk index
                                      ├── orders/outbox + engine bindings
                                      ├── settlement records + insurance pool
                                      └── bridge transfer table
  collateral transfer ─────────────► delivery-bridge (spot escrow ⇄ delivery account, base coin)

delivery ledger
  ├── outbox ─► delivery-dispatcher ─► packed supervisor engine shard (one symbol/contract)
  │                                     fills/lifecycle ─► delivery-ingestor / D21 router
  │                                                         └─► ApplyDeliveryEvents / Postings
  ├── delivery-mark (index + 30s SMA basis + 30-min settlement window)
  │      ├── NATS/HTTP mark + settlement-window read
  │      └── optional mark checkpoint / conditional trigger
  ├── delivery-expiry (batched contracts) ─► CloseOnly / ExpiryHalt / SettleDeliveryBatch / Delist
  └── delivery-liquidator (batched contracts) ─► StartLiquidationAuction / insurance / ADL

operator (existing Lease) ─► DeliveryLedgerService, TradingSymbol/SymbolDeployment/SymbolRoute,
                             MarketDataRegistration, LiveContract, contracts/workers/expiry/targets
                             ConfigMaps, quarterly listing planner
market data / terminal ─────► engine feed + delivery mark/settlement + contract status/expiry UI
```

The match engine is unchanged. Delivery is a **ledger/accounting + dated lifecycle** product:
engine orders carry contract quantity and USD price; the delivery ledger owns inverse notional/PnL,
base-coin margin/fees, mark/settlement, expiry and insurance.

## 3. Data model and accounting

### 3.1 Contract spec

```rust
pub struct DeliveryContractSpec {
    pub contract_id: u32,
    pub target: u64,
    pub symbol_id: u32,
    pub base_asset: u32,              // BTC/ETH/...: collateral, margin, fees, settlement
    pub quote_asset: u32,             // USD: price/index unit
    pub contract_multiplier: Fixed,   // USD per contract: 100 BTC/ETH, 10 alts
    pub price_tick: Fixed,
    pub qty_step: Fixed,              // 1 contract
    pub min_order: Fixed,
    pub max_order: Fixed,
    pub max_position: Fixed,
    pub max_leverage: u32,
    pub margin_tiers: Vec<DeliveryMarginTier>,
    pub maker_fee_rate: Fixed,
    pub taker_fee_rate: Fixed,
    pub settlement_fee_rate: Fixed,   // defaults to taker fee
    pub liquidation_fee_rate: Fixed,
    pub price_band_bps: u32,
    pub expiry_ts: u64,               // last Friday Mar/Jun/Sep/Dec 08:00 UTC
    pub last_trade_ts: u64,           // <= expiry_ts (normally equal)
    pub settlement_ts: u64,           // >= expiry_ts (+ delay)
    pub cutoff_before_expiry_ms: u64, // 600_000 (10 min)
    pub settlement_window_ms: u64,    // 1_800_000 (30 min)
    pub min_settlement_samples: u32,  // default 1_800
    pub settlement_sources: Vec<String>, // fallback HTTP/file/static for lab/DR
    pub mark_max_age_ms: u64,
    pub mark_max_deviation_bps: u32,
    pub insurance_pool: u32,          // shared per cell by default
    pub delist_after_ms: u64,         // optional retention before Delisted
    pub status: DeliveryContractStatus,
    pub contract_type: DeliveryContractType, // CurrentQuarter | NextQuarter
    pub display_alias: String,        // e.g. BTCUSD_QUARTER for current quarter
}

pub struct DeliveryMarginTier {
    pub max_notional_base: Fixed,     // position value in base coin (BTC)
    pub max_leverage: u32,
    pub maintenance_margin_rate: Fixed,
    pub maintenance_amount_base: Fixed, // tax-bracket offset in base coin
}

pub enum DeliveryContractStatus {
    Draft, Listed, Trading, CloseOnly, ExpiryHalt, Settling, Settled, Delisted,
}
```

Validation mirrors `OptionContractSpec` plus delivery rules: positive multiplier/ticks/maxima,
non-empty ordered margin tiers, `last_trade_ts <= expiry_ts <= settlement_ts`,
`cutoff_before_expiry_ms < expiry_ts`, `settlement_window_ms > 0`, `min_settlement_samples <=
settlement_window_ms / 1000`, valid asset/quote/base ids, fee/band bounds, nonzero insurance pool.

Status semantics (copied from options):

- `Trading`: new risk allowed.
- `CloseOnly`: only reduce-only placements/cancels/reductions; no new risk.
- `ExpiryHalt`: no new orders; working orders cancelled; expiry worker waits for cancel grace.
- `Settling`: ledger owns positions; no orders (including reduce-only); `SettleDeliveryBatch` pages.
- `Settled`/`Delisted`: positions removed; late fills/events ignored (no reopen); history retained.

### 3.2 Position, order and settlement records

```rust
pub struct DeliveryPosition {
    pub user: u64,
    pub contract: u32,
    pub size: Fixed,              // signed contracts: + long, - short
    pub entry_price: Fixed,       // USD; harmonic average on increases
    pub margin: Fixed,            // isolated base-coin margin
    pub realized_pnl: Fixed,      // base coin
    pub liquidation_price: Fixed, // USD; 0 = not liquidatable by price (short with large margin)
    pub state: PositionState,     // Open | Liquidating | Closed
    pub opened_seq: u64,
    pub updated_seq: u64,
}

pub struct DeliveryOrderIntent { /* perp OrderIntent shape */
    pub id: u128, pub client_key: u128, pub user: u64, pub contract: u32,
    pub side: OrderSide, pub price: Fixed, pub volume: Fixed, pub filled_volume: Fixed,
    pub reduce_only: bool, pub leverage: u32,
    pub hold_id: u128, pub hold_asset: u32, pub hold_amount: Fixed,
    pub state: OrderState, pub cancel_pending: bool,
    pub pending_amend: Option<PendingAmend>,
    pub engine_id: Option<u64>, pub engine_sequence: Option<u64>,
    pub cell: u32, pub decision_id: Option<u128>,
    pub engine_order: Order, pub created_seq: u64, pub updated_seq: u64,
}

pub struct DeliverySettlement {
    pub contract: u32,
    pub epoch: u64,
    pub settlement_price: Fixed,       // USD
    pub settlement_ts: u64,
    pub window_start_ms: u64,
    pub window_end_ms: u64,
    pub sample_count: u32,
    pub evidence: String,
    pub created_seq: u64,
}

pub struct DeliverySettlementRecord {
    pub contract: u32, pub user: u64,
    pub contracts: Fixed,             // signed contracts closed
    pub entry_price: Fixed, pub settlement_price: Fixed,
    pub realized_pnl: Fixed,          // gross inverse PnL in base coin
    pub settlement_fee: Fixed,        // base coin
    pub shortfall: Fixed,             // base coin uncovered by collateral/insurance
    pub long: bool, pub seq: u64,
}
```

Position stores **no funding_index**; there are no funding states, sweeps, or funding pool accounts.
`OrderIntent` keeps the perp outbox/amend/reduce-only/conditional fields. `DeliverySettlement` is
immutable per contract; `DeliverySettlementRecord` stays after position removal so settlement
history is reproducible.

### 3.3 Events and commands

`DeliveryEvent` mirrors `PerpEvent` with `contract`/`target` context: event id, kind
(Fill/Rested/Cancelled/Triggered/Expired/Rejected/Amended), order sequence, counterparty/previous
sequence, side, price, volume (contracts), plus engine notional/fee fields (engine order fee rates
are zero; the ledger computes base-coin fees from spec/role and ignores zero event fees for
delivery). `DeliveryPosting` mirrors `PerpPosting` with signed contract volume, price, side, role,
and idempotency key; each cell computes its own base-coin fee from its replicated contract spec.

`DeliveryCommand` (append-only variants; wire v1 starts here):

- `ConfigureContract { spec }`, `SetContractStatus { contract, status }`
- `CreditCollateral` / `DebitCollateral` (bridge, idempotent by `transfer_id`)
- `PlaceDeliveryIntent` / `PlaceDeliveryIntentWithClientOrderId`, `CancelDeliveryIntent`,
  `AmendDeliveryIntent`
- `PlaceDeliveryConditional` / `CancelDeliveryConditional` / `TriggerDeliveryConditional` (reuse
  perp mark-conditionals; optional in first slice, included in V1 scope)
- `BindDeliveryOrder`, `RejectDeliveryOrder`, `ConfirmAmend`, `RejectAmend`,
  `AckAmendDispatch`, `CancelDeliveryOrder`, `ExpireDeliveryOrder`
- `ApplyDeliveryEvents { target, engine_id, events }`,
  `ApplyDeliveryPostings { target, engine_id, cursor, postings }`
- `SetTargetStatus` (close-only gate), `SetMarkCheckpoint { epoch, marks }`
- `ClaimOutbox { worker, now_ms, lease_ms, limit, targets }`
- `BeginBridgeTransfer` / `AdvanceBridgeTransfer` / `FailBridgeTransfer` / `SetBridgeBacking`
- `StartLiquidation` (compatibility), `StartLiquidationAuction`, `FundInsurance`
- `SettleDeliveryBatch { contract, epoch, settlement_price, settlement_ts, evidence, max_positions }`
- `Batch { commands }`

No funding commands (`BeginFundingSweep`/`SettleFundingChunk`/`EndFundingSweep` are absent).

### 3.4 Accounts and zero-sum accounting

All asset flows are in `spec.base_asset`:

- `AccountKey::user(user, base_asset, Available|Held)` — user collateral/holds.
- `AccountKey::clearing(base_asset)` — realized PnL/position counterparty.
- `AccountKey::fee(base_asset)` — trading, liquidation and settlement fees.
- `AccountKey::insurance(pool, base_asset)` + `InsuranceFund { pool, balance }` — shared cell
  insurance vault (backstop, liquidation surplus, settlement shortfall cover).
- `AccountKey::external(base_asset)` — bridge boundary/backing.

Every command must preserve the balanced-accounts invariant and `validate()` (sum of account
buckets zero per asset, positions margin/held consistency, open interest/position counts, derived
indexes, outbox/lease invariants). There is no funding account. A user's available balance never
goes negative; deficits draw insurance and are recorded as shortfall/bad debt for audit.

### 3.5 Inverse math module

A dedicated `delivery_ledger/src/math.rs` owns checked `Fixed` formulas and unit tests; state/risk
code must not re-derive them inline.

```text
notional_base(contracts, multiplier, price)
    = abs(contracts) * multiplier / price

initial_margin(contracts, multiplier, price, leverage, tiers)
    = notional_base / min(leverage, tier.max_leverage)      # tier from worst-case notional

maintenance_margin(contracts, multiplier, mark, tiers)
    = max(notional_base * tier.mmr - tier.maintenance_amount_base, 0)

unrealized_pnl(position, mark)
    = position.size * multiplier * (1/entry_price - 1/mark)

realized_pnl(closed_signed_contracts, entry_price, fill_price)
    = closed_signed_contracts * multiplier * (1/entry_price - 1/fill_price)

fee_base(contracts, price, rate)
    = abs(contracts) * multiplier / price * rate

entry_price_after_add(old_size, old_entry, add_size, fill_price)
    = (old_size + add_size) / (old_size/old_entry + add_size/fill_price)

liquidation_price(position, tier)  # margin > 0; A = tier.maintenance_amount_base
    long:  qM * (1 + mmr) / (margin + qM/entry + A)
    short: qM * (1 - mmr) / (qM/entry - margin - A)        # <=0 -> 0 (no price liquidation)
    qM = abs(size) * multiplier

bankruptcy_price(position)
    long:  qM / (margin + qM/entry)
    short: qM / (qM/entry - margin)                        # <=0 -> 0 (no bankruptcy by price)

settlement_pnl = size * multiplier * (1/entry - 1/settlement_price)
settlement_fee = abs(size) * multiplier / settlement_price * settlement_fee_rate
```

Implementation rules:

- All operations use checked `i128`/`Fixed` helpers; overflow rejects the command/decision, never
  wraps. Division guards `price > 0`, `entry > 0`, `size != 0`, denominator > 0.
- Holds/margin/fees round **up** to the base asset precision unit (e.g., 8 decimals for BTC) to
  avoid under-collateralization; realized PnL is signed exact; settlement shortfall is recorded.
- For an order, use a conservative `worst_price`: limit orders use `min(mark, limit_price)` (base
  notional is larger at lower price); market orders use mark (or mark lower band edge) and require a
  healthy mark. V1 reuses perp's order-level hold (`IM` on order notional at worst price + max fee
  rate) and fill-time margin target; Binance's `cost = IM + open loss` and total-position tier
  top-up are a documented Phase 2 refinement (open item).
- On a fill: close/reduce/flip using the signed closed quantity; entry price is harmonic on
  increase; flip realizes the old side at the fill and opens residual at the fill; partial close
  releases margin proportionally; full close releases the entire claim; margin target for the open
  residual is taken from hold then available (same perp pattern).
- Liquidation ladder ordering is unchanged from perp (longs liquidatable when `mark <=
  liquidation_price`, shorts when `mark >= liquidation_price`); `liquidation_price = 0` positions
  are excluded from the price ladder but still evaluated by health/equity checks if needed.

### 3.6 Risk indexes and derived state

Copy the perp state indexes and rebuild-on-load invariants:

- `risk_index[contract]` long/short ladders ordered by liquidation price, updated in place for
  proportional partial closes (same pattern as perp).
- `reduce_reserved[(user, contract, side)]` for sibling reduce-only open volume; fill guard rejects
  a reduce-only fill that would flip the position.
- `instrument_positions` / `open_interest` / `position_counts` / `user_positions` / `orders` /
  `outbox` / `outbox_leases` / `terminal_orders` / `client_keys` / `seen_fills` / `router_bindings`
  / `engine_cursors` / `target_status` / `bridge_transfers` / `bridge_backing` / `decisions` /
  `conditionals` / `active_liquidations` / `active_adls` / `adl_index` / `insurance_pools`.
- `contract_positions[(contract, user)]` for paged settlement/risk reads (options pattern), plus
  `settlement_cursor` and `settlement_records`; `contracts` map + `status`.
- Derived indexes are rebuilt deterministically on load/snapshot restore; `validate()` checks them.

## 4. Lifecycle flows

### 4.1 Order placement and fill

```text
BFF /delivery/v1 order
  ├─ read contract spec/status/mark; reject if not Trading (unless reduce-only in CloseOnly)
  ├─ validate side/price/volume tick/step/max, leverage tier, price band, mark health
  ├─ compute base-coin hold (order-level IM at worst price + max fee)
  ├─ PlaceDeliveryIntent (reserve hold, create order + submit outbox in one apply)
  ├─ return durable 202 intent id/status (default ledger-only entry; no inline engine write)
delivery-dispatcher
  ├─ ClaimOutbox lease; submit engine Place (client key delivery-intent:<id>, zero engine fees)
  └─ BindDeliveryOrder / RejectDeliveryOrder / AckAmendDispatch / CancelDeliveryOrder
engine fills/lifecycle
  └─ delivery-ingestor / D21 router
       ├─ ApplyDeliveryEvents (same cell) or ApplyDeliveryPostings (cross-cell)
       └─ settle fee in base coin, apply signed position/margin/PnL, update risk index
```

- Reduce-only orders post no initial margin and hold only the worst-case base-coin fee reserve
  (BFF ticket economics and ledger placement/conditional/amend enforce the fee-only hold; any
  larger submitted hold is clamped to the reserve) and reserve sibling volume; the fill path
  rejects a reduce-only fill that would flip the position.
- Cancel/amend/expiry release unused holds and amend deltas; amend confirmation applies ordered
  engine events (an earlier fill uses old terms, then `Amended` binds new sequence/open volume).
- A late fill on a terminal order settles volume/position without reopening the order (same perp
  semantics); a late fill on a `Settled`/`Delisted` contract is ignored (no position reopen after
  settlement).
- BFF pre-trade gate rejects stale/unhealthy mark or out-of-band limit price for risk-increasing
  orders; reduce-only/cancels skip the gate so de-risking remains possible.

### 4.2 Liquidation, ADL and insurance

Reuse the perp decision/auction/waterfall flow with inverse math:

1. `delivery-liquidator` reads live mark and bounded risk pages per contract; skips unhealthy/stale
   mark; stops proposing when contract status is `ExpiryHalt`/`Settling`/`Settled`/`Delisted`
   (allows `Trading`/`CloseOnly`).
2. Ranks candidates by health/gap, sizes partial-first close (reuse perp `target_volume` formula
   with inverse equity/maintenance margin), submits `StartLiquidationAuction` with deterministic
   `decision_id`, `mark_epoch`, `mark`, `position_seq`.
3. Ledger validates mark/sequence/health/band/volume, computes inverse bankruptcy price, creates
   engine-order ADL counterparties at bankruptcy price (inverse base notional ranking), insurance
   backstop order for residual, then the reduce-only liquidation IOC at the mark band edge. All in
   outbox order; dispatcher remains sole engine writer.
4. Fills settle at current equity; `settle_liquidation_delta` computes base-coin liquidation fee and
   surplus/shortfall; shortfall waterfall: cell insurance pool → profitable-position ADL margin
   clawback ranked by leveraged PnL → pro-rata socialized loss weighted by base notional. Base-coin
   accounts are credited/debited against clearing.
5. `delivery-liquidator` sweeps unfilled auction orders after risk-order TTL via `risk_orders`
   cancel path. `StartLiquidation` compatibility path stays for tests/rollback.

### 4.3 Expiry and settlement

```text
Trading
  │ cutoff = expiry_ts - cutoff_before_expiry_ms (10 min)
  ▼
CloseOnly          (ledger/BFF reject new risk; cancels/reduce-only allowed)
  │ expiry_ts / last_trade_ts (08:00 UTC)
  ▼
ExpiryHalt         (no orders; cancel all working orders; wait cancel grace; force-expire stale)
  │ no non-terminal orders and settlement_ts reached
  ▼
Settling           (immutable DeliverySettlement price record; SettleDeliveryBatch pages users)
  │ all positions closed
  ▼
Settled ──(delist_after_ms / retention)──► Delisted
```

`delivery-expiry` (batched per cell) drives phases:

1. Promote `Listed` → `Trading` at `open_ts` (or immediately for static bootstrap).
2. At `cutoff`: `SetContractStatus(CloseOnly)`.
3. At `expiry_ts`: `SetContractStatus(ExpiryHalt)`; list open orders; request cancel via
   dispatcher; wait bounded cancel grace; force `ExpireDeliveryOrder` for stale working orders so
   holds/outboxes retire. Settlement is refused while any non-terminal order exists.
4. At `settlement_ts` (configurable delay after expiry, e.g., 5s to capture the final sample):
   obtain settlement price:
   - Primary: `delivery-mark` `GET /v1/settlement/{contract}` returns the 30-minute window average,
     sample count, window bounds, health/evidence; require `sample_count >= min_settlement_samples`
     (default 1,800) and healthy window.
   - Fallback for lab/DR: configured `settlement_sources` (static/file/HTTP) with source quorum
     (`SourceSample`/`quorum_price` borrowed from options); record source labels/evidence.
   - If no valid price/window: fail closed (log/alert; do not settle, do not invent a price;
     operator can postpone/retry, matching Binance's extreme-condition postponement).
5. Submit `SettleDeliveryBatch { contract, epoch: 1, settlement_price, settlement_ts, evidence,
   max_positions }`; first accepted call writes immutable `DeliverySettlement` and sets status
   `Settling`; concurrent/restarted workers adopt the existing record if price/epoch matches and
   continue paging from `settlement_cursor`.
6. `settle_position` for each user in user-id order:
   - `gross = size * M * (1/entry - 1/settlement_price)` (base coin)
   - `fee = |size| * M / settlement_price * settlement_fee_rate` (base coin; default taker rate)
   - release isolated margin (held → available), apply gross PnL vs clearing, charge fee to fee
     account, remove position/derived indexes, record `DeliverySettlementRecord`; if net available
     would go negative, clamp at zero, draw insurance pool, record shortfall; user balance never
     negative.
   - settlement fee applies to all settled positions (long and short), same as Binance.
7. When no positions remain: set status `Settled`, remove settlement cursor; after
   `delist_after_ms` set `Delisted` and drop contract gate/target reservations; retain immutable
   settlement record and per-user settlement history (bounded/archived per retention policy).
8. Quarterly rollover: operator promotes next quarter to `CURRENT_QUARTER` (alias
   `BTCUSD_QUARTER`) and lists a new `NEXT_QUARTER` contract after settlement/delist + configured
   listing delay; existing current/next engine children and ledger stay up (config reload).

### 4.4 Listing and rollover

Borrow options daily-expiry planner concepts:

- `DeliveryLedgerService.spec.listing` (enabled, quarter months, expiry weekday/time, listing delay
  after settlement, contract template, retention). The Lease-elected operator computes expiry dates
  (last Friday of Mar/Jun/Sep/Dec at 08:00 UTC), deterministic contract IDs/slugs (e.g.,
  `btcusd-260327`), and materializes in dependency order:
  1. `TradingSymbol` + `SymbolDeployment` + `SymbolRoute` (engine child slot in the coin's packed
     supervisor shard; `ConfigureSymbol` via existing actuator);
  2. contract binding in `DeliveryLedgerService.spec.contracts` / rendered `contracts.json` (ledger
     bootstrap hot-reloads and submits idempotent `ConfigureContract`);
  3. `MarketDataRegistration` + `LiveContract` (product Delivery) and feed readiness;
  4. `delivery-mark`/`delivery-expiry`/`delivery-liquidator`/dispatcher/ingestor/BFF target config
     files (hot reload by content hash; no pod restart);
  5. enable target only after engine/feed/ledger are ready.
- Deterministic IDs: never reuse a retired contract ID/slug; old data dirs are archived/retired
  after retention. Current/next `contract_type` and `display_alias` update on rollover; `BTCUSD_QUARTER`
  resolves to the current quarter in BFF/market data/API.
- **Implemented 2026-12-22:** `DeliveryLedgerService.spec.listing` drives a pure quarterly planner
  (`delivery_plan.rs` / `delivery_chain.rs`) materialized by the operator: last-Friday
  Mar/Jun/Sep/Dec expiry dates, deterministic contract/symbol ids and dated slugs, packed
  supervisor slot binding, `currentQuarter`/`nextQuarter` + `BTCUSD_QUARTER`/`BTCUSD_NEXT_QUARTER`
  alias rollover, and retirement of obsolete generated symbols/deployments/routes. Static
  `contracts` remain untouched when the planner is absent/disabled. The CR, `LiveContract`,
  `MarketDataRegistration` and BFF targets pick up alias/type changes; the delivery ledger's
  bootstrap runs once at process start and skips existing contract ids, so live ledger contract rows
  retain their first-bootstrap `displayAlias`/`contractType` until a fresh cell/snapshot.

## 5. Services and workers

| Binary | Role | Borrowed from / changes |
|---|---|---|
| `delivery-ledger` | Raft voter + API/status/console; state machine | `perp-ledger`/`options-ledger` + new types/state/math/settlement |
| `delivery-dispatcher` | Sole engine writer; claim outbox leases, batch engine writes | `perp-dispatcher` + renamed types; zero engine fees; targets file optional |
| `delivery-ingestor` | Ordered engine events → ledger; D21 multi-target router/postings | `perp-ingestor` + renamed types; same-page amend fix already present; contract status guard |
| `delivery-bridge` | Base-coin spot escrow ↔ delivery collateral | `perp-bridge` + shared `ledger-kit` bridge; asset = base coin |
| `delivery-mark` | Multi-contract index/mark + 30s SMA basis + settlement-window accumulator; NATS/HTTP/checkpoint/trigger | `perp-mark` structure + delivery formula/window; no funding fields; one per cell |
| `delivery-expiry` | Batched phase driver + settlement price source + paged `SettleDeliveryBatch` + delist | `options-expiry` phase driver + `risk.rs` quorum + delivery settlement |
| `delivery-liquidator` | Batched mark-triggered liquidation proposal/auction/backstop TTL | `perp-liquidator` + inverse math/status guard |
| `delivery-worker-supervisor` | One pod per cell runs dispatcher/ingestor/bridge/expiry/mark/liquidator children | `options-worker-supervisor` (copy or extract shared) |
| `delivery-cli` | Contract/account/position/risk/settlement/bridge/outbox admin + reads | `perp-cli`/`options-cli` |

Worker details:

- **delivery-mark:** one process serves all contracts in the cell; reads configurable index/venue
  sources; per contract computes index, basis, 30s SMA basis, mark; during final 30 min computes
  running average of index samples; maintains a 1,800-sample ring per contract and exposes
  `GET /v1/mark/{contract}` and `GET /v1/settlement/{contract}` (`ready`, `windowStartMs`,
  `windowEndMs`, `sampleCount`, `average`, `healthy`, `sources`, `evidence`). Publishes `MarkView`
  over NATS `<prefix>.mark.<contract>` and HTTP; optional coarse checkpoint and mark TP/SL trigger.
  Mark health gates match perp: stale/unhealthy blocks new risk; mark is never clamped to band;
  price-band sweep on checkpoint cancels out-of-band risk-increasing orders.
- **delivery-expiry:** one batched child drives every contract in `delivery-expiry-0.json` with
  independent phase state; a failing contract does not block others. Uses `delivery-mark` window
  endpoint primarily; fallback sources only when configured. Reuses cancel grace (30s), page limit,
  `max_positions`, idempotent settlement cursor; logs/metrics phase/settled/price/shortfall.
- **delivery-liquidator:** one batched child reads risk pages for all contracts; per-contract mark
  and status gates; respects decision budgets, per-contract/per-cell/notional budgets; stops in
  `ExpiryHalt`; sweeps risk-order TTL.
- **Supervisor:** `workers.json` rendered by operator with child binaries/args; `expiry-0.json` and
  `contracts.json` mounted; `rolloutBatch` start/stop, restart backoff, `/health`, `/ready`,
  `/processes`. A static perp-style separate Deployment mode can remain a compatibility fallback if
  needed, but supervisor is the default for delivery.

## 6. Control plane, engine placement and deployment

### 6.1 `DeliveryLedgerService` CRD (proposed)

New CRD `delivery-ledgerservices.matching.io` (`DeliveryLedgerService`), modelled on
`PerpLedgerService`/`OptionLedgerService`:

```yaml
apiVersion: matching.io/v1
kind: DeliveryLedgerService
metadata:
  name: delivery-btc
spec:
  cell: match-eu-1
  image: matchengine-delivery-ledger:...
  release: { wireVersion: 1, snapshotVersion: 1 }
  replicas: 3                      # 1 lab / 3 production; odd
  apiPort: 7500                    # example; status port derived/configured
  instancePrefix: delivery
  spotLedger: spot-btc
  escrowUser: "18446744073709551615"
  asset: BTC                       # base/collateral/settlement coin
  markNatsSubjectPrefix: md.match-eu-1.delivery-btc
  walSync: true
  snapshotLogs: 100000
  snapshotIntervalMs: 1800000
  maxSnapshotBytes: 268435456
  readBudget: { maxInflightReads: 256, maxInflightReadUnits: 4096, readUnitsPerSec: 100000 }
  contracts:
    - symbol: btcusd-260327      # TradingSymbol
      target: 1
      contract: 1
      contractType: currentQuarter
      displayAlias: BTCUSD_QUARTER
      multiplier: "100"
      priceTick: "0.1"
      qtyStep: "1"
      minOrder: "1"
      maxOrder: "1000000"
      maxPosition: "1000000"
      maxLeverage: 50
      makerFee: "0.0002"
      takerFee: "0.0005"
      settlementFee: "0.0005"
      liquidationFee: "0.01"
      priceBandBps: 500
      expiryTs: 1790323200000    # 2026-09-25 08:00 UTC example
      lastTradeTs: 1790323200000
      settlementTs: 1790323205000
      cutoffBeforeExpiryMs: 600000
      settlementWindowMs: 1800000
      minSettlementSamples: 1800
      settlementSources: []
      insurancePool: 1
      marginTiers: [ ... ]
      mark: { venues: [coinbase, kraken, bitstamp, binance], minSources: 2, ... }
    - symbol: btcusd-260626
      target: 2
      contract: 2
      contractType: nextQuarter
      ...
  listing:
    enabled: true
    quarterMonths: [3, 6, 9, 12]
    expiryWeekday: friday
    expiryTimeUtc: "08:00"
    listingDelayAfterSettlementMs: 3600000
    contractTemplate: { ... }
  workers:
    dispatcher: true
    ingestor: true
    bridge: true
    mark: true
    expiry: true
    liquidator: true
    mode: supervisor
    pageLimit: 128
    pollMs: 1000
    expiryMaxPositions: 1000
    rolloutBatch: 8
  resources: { ... }
  paused: false
```

Validation: cell exists; `asset` matches contracts' base asset; spot ledger exists; contracts have
unique target/contract/symbol and valid ticks/multipliers/expiry; replicas odd; image/release
compatible; listing calendar valid; worker settings valid; console host optional. Operator renderer
creates StatefulSet/Services/PDB/NetworkPolicy/ConfigMaps (`contracts.json`, `workers.json`,
`delivery-expiry-0.json`, `delivery-targets.json`), engine placement references via existing
`TradingSymbol`/`SymbolDeployment`/`SymbolRoute`, `MarketDataRegistration`, `LiveContract`; status
reports phase/replicas/contracts/registered/discovery ready/listings/settlement status.

### 6.2 Engine placement

- Each delivery contract is one `TradingSymbol`/`SymbolShard` engine group; use existing **packed
  supervisor** mode (one 3-pod shard per coin/capacity bucket, one single-symbol child per contract
  per pod) so current+next quarter share 3 pods, with `processes.json` add/remove for rollover and
  no pod restart. Dedicated shard remains available for a hot contract.
- Engine `ConfigureSymbol`: symbol id, base/quote assets, tick/step, price/qty decimals, fee asset
  policy; delivery ledger sends engine orders with `maker_fee_rate = taker_fee_rate = 0` (ledger
  computes base-coin fees) and `VolumeUnit::Base` (contracts as volume). No multi-book engine.
- Ports/IDs/data dirs follow existing shard allocation (`httpPort = shard.httpBasePort + slot`,
  `raftPort = httpPort + 1000`, `raftIdOffset = shardBase + contractIndex * voters`, immutable
  contract slug as `--instance-prefix`, never reuse a slug for a new contract).

### 6.3 Order-system and market-data integration

- `OrderSystemProduct`/`Product` add `Delivery`; `OrderSystemTarget` adds
  `deliveryLedgerAddr`, optional `deliveryLedgerShards`, `deliveryContract`, `deliveryTarget`,
  `deliveryMarkAddr`, optional `deliveryTargetsFile` (dynamic reload like options). Operator renders
  `delivery-targets.json` with catalog revision; BFF reloads on content hash.
- `LiveContract` adds `LiveProduct::Delivery` with terms (expiry, last trade, settlement, cutoff,
  multiplier, tick/step, fees, contract type/alias), engine members, feed registration, ledger
  binding (`DeliveryLedgerService/name`), status/phase/settlement fields; `MarketDataRegistration`
  per contract; feed derivation in `k8s_control_plane/src/feed.rs` reused.
- Market data: engine feed streams serve book/trades/klines; `delivery-mark` source feeds public
  `markPrice`/`indexPrice` and settlement window/expiry metadata; public WS streams expose delivery
  contract ticker/mark/expiry; terminal reuses perp workspace with contract selector, expiry
  countdown, basis/APR, delivery countdown, settlement history.

### 6.4 Backup, console, docs and release

- Backup/restore adds `--kind delivery-ledger` (PVC/catalog labels, `MRDLVSNAP` snapshot verify,
  restore validation); console `/console/` on status listener reuses perp console with delivery
  read keys; CLI exposes contract/account/position/risk/settlement/bridge/outbox/insurance reads.
- Adding `DeliveryLedgerService` changes CRD totals; update `README.md`, `README_CN.md`,
  `AGENTS.md`, `docs/KUBERNETES_CONTROL_PLANE.md`, `docs/ETCD_STORAGE.md`,
  `docs/CONTRACT_BILLBOARD.md`, `docs/API_REFERENCE.md` and `scripts/check-docs.py` in the
  implementation slice. Document delivery wire/snapshot versions and release-train rule (no mixed
  rolling upgrade; upgrade all voters/workers together or stop the group).

## 7. BFF and API design

### 7.1 Native `/delivery/v1` (V1 target)

| Route | Purpose |
|---|---|
| `GET /delivery/v1/contracts`, `GET /delivery/v1/contracts/{symbol}` | Contract list/terms/status/expiry/alias (`BTCUSD_QUARTER` resolves current) |
| `GET /delivery/v1/mark/{symbol}`, `GET /delivery/v1/index/{pair}` | Mark/index/basis/health, settlement window countdown/status |
| `GET /delivery/v1/depth`, `/trades`, `/klines` | Public market data (delegates to market-data service/engine) |
| `GET /delivery/v1/account`, `/positions`, `/orders`, `/orders/{id}` | Ledger reads (routed user shard; no inferred engine state) |
| `POST /delivery/v1/order`, `DELETE /delivery/v1/order/{id}`, `POST /delivery/v1/order/{id}/amend` | Durable intent/outbox; BFF validates contract status/mark/band/hold; returns 202 by default |
| `POST /delivery/v1/order/cancel-all` | Scoped cancel for contract/portfolio (optional) |
| `GET /delivery/v1/margin/quote` | Inverse IM/MM/fee/hold/leverage quote |
| `GET /delivery/v1/settlements`, `/settlements/{symbol}` | Immutable delivery price + user settlement history |
| `GET /delivery/v1/transfers`, `POST /delivery/v1/transfers` | Base-coin bridge deposit/withdraw intents |
| WS `/delivery/v1/ws` or existing `/md/ws` + private stream | Public mark/index/expiry/orderbook/trades; private order/fill/position/settlement updates |

V1 order types: limit/market with GTC/IOC/FOK, reduce-only, cancel/amend, mark TP/SL conditionals;
reject unsupported shapes (stop/trailing/pegged/iceberg/quote-volume) with stable errors before
hold/intent. `BTCUSD_QUARTER` alias resolves to current quarter; canonical dated symbol accepted.

### 7.2 Binance COIN-M compatibility (later)

Map `/dapi/v1` endpoints (`exchangeInfo`, `depth`, `trades`, `klines`, `premiumIndex`, `order`,
`openOrder`, `openOrders`, `allOrders`, `cancel`, `positionRisk`, `account`, etc.) and WS streams
(`<symbol>@markPrice`, `<pair>@indexPrice`, depth/trade/kline, user data) onto the native delivery
BFF/ledger. Do not change delivery semantics to fit compatibility; document gaps like options
`OPTIONS_BINANCE_API.md`. Delivery-specific differences: no funding endpoints; `contractType`
CURRENT_QUARTER/NEXT_QUARTER; `deliveryDate`; settlement price/history; close-only errors.

## 8. Failure/recovery, invariants and rollout

- **Raft/durability:** separate `MRDLVSNAP` v1 snapshot; WAL fsync configurable (durable default);
  snapshot timer/log-count policy; no mixed-version rolling upgrade (wire v1/snapshot v1 coupled).
- **Order/fill idempotency:** deterministic client keys, replicated outbox leases, persisted engine
  cursors, `(target, log_index, ordinal)` dedupe, retained bindings; duplicate events/retries do
  not double-apply. Same-page amend/fill handling is inherited from perp.
- **Settlement idempotency:** immutable `DeliverySettlement`; first valid price/epoch wins; a
  different price/epoch rejects; settlement pages idempotent by cursor/user; restart resumes from
  cursor; `Settled` rejects orders/late fills; `Delisted` after retention.
- **No negative balances / conservation:** every mutation preserves balanced accounts and
  `validate()`; shortfall draws insurance and is recorded; insurance pool/backstop hold returns on
  cancel; bridge backing gate blocks new risk when spot escrow < liability.
- **Mark/oracle safety:** stale/unhealthy/outlier index blocks new risk and triggers; live fetch
  failures never publish or checkpoint `mockIndex`; live-mode mock-only provenance is rejected by
  the publisher, BFF guard and liquidator; mark checkpoints and recent BFF marks reject jumps over
  `max_mark_deviation_bps`; mark never clamped; settlement fails closed if 30-min window
  missing/unhealthy/insufficient samples; fallback source quorum only when configured; evidence
  recorded.
- **Expiry safety:** close-only T-10m enforced in BFF and ledger; halt/cancel grace prevents
  stranded holds; settlement refused while orders remain; liquidator stops in `ExpiryHalt`;
  `Settling` refuses all orders.
- **Bridge:** shared idempotent spot escrow flow; base asset; `bridge_not_backed` gate; pending/
  failed/stuck transfer metrics.
- **Rollout:** separate release train; engine unchanged; workers/voters upgraded together; config
  files hot-reload for listing/rollover; operator Lease avoids duplicate planners; `DeliveryLedgerService`
  status/conditions gate readiness; backup/restore includes new ledger kind; docs/check-docs updated.
- **Failure drills:** kill/restart voter/leader, dispatcher/ingestor/expiry/mark/liquidator kills
  mid-settlement, bridge crash between legs, mark source outage during final 30 min, engine target
  loss, rollover during live trading, snapshot restore/verify, no duplicate settlement/double
  margin.

## 9. Testing and acceptance gates

| Layer | Tests / gates |
|---|---|
| Math | Binance worked examples; harmonic entry; long/short PnL; partial close/flip; fees base coin; IM/MM tax bracket; liquidation/bankruptcy long/short/no-price-liquidation short; settlement fee/PnL; rounding/overflow |
| State | contract validation/status gates; holds/outbox/leases; reduce-only flip guard; risk index updates; liquidation auction/ADL/backstop/insurance/shortfall; settlement paging/idempotency/immutability; canonical/snapshot round-trip/validate; retention/archival |
| Pipeline | ledger + engine + dispatcher + ingestor end-to-end: place/fill/close, amend/fill ordering, reduce-only, liquidation, expiry close-only/halt/cancel, settlement all positions, late fill after settlement ignored |
| Workers | dispatcher/ingestor reconnect/restart; mark source guards and final-30min convergence; expiry phases and source fallback; liquidator budgets/status stop; supervisor child reload/restart |
| BFF/API | delivery target config/reload; inverse margin quote; contract status/close-only/alias; mark/band gate; order/position/settlement reads; rate limits/freeze; private stream |
| Control plane | CRD validation/render; `DeliveryLedgerService` status/conditions; listing planner deterministic IDs/rollover/retire; `LiveContract`/`MarketDataRegistration`; backup/restore; `check-docs.py`/pins |
| Market data/terminal | delivery mark/index/settlement WS/REST; contract selector/expiry countdown/basis/APR; close-only/settled UI; history |
| Ops/perf | 100k/1M-position settlement drill; snapshot/restart/soak; kill/restart/leader-change drills; live quickstart demo (bridge, trade, expiry with short window, settlement, rollover) |

Acceptance gates for V1: all math/state/pipeline/expiry tests; zero balance/accounting violations;
settlement idempotent across restart; close-only enforced; no dropped intents/outbox; control plane
renders and rolls cleanly; live quickstart end-to-end including a forced near-term expiry contract;
docs/API/ETCD/BILLBOARD/CRD counts updated; existing spot/perp/options suites unchanged and green.

## 10. Phased implementation

1. **Phase 0 — documents and decisions (this set).** Confirm D1–D16, open questions in
   [`README.md`](./README.md), index source strategy and API scope.
2. **Phase 1 — ledger core (landed).** Created `delivery_ledger` from the `perp_ledger` template
   with `math.rs`, delivery contract/status/settlement types, inverse state/margin/PnL/liquidation/
   settlement, snapshot/wire v1 (`MRDLVSNAP`), bootstrap/API/client/status/CLI and unit/invariant
   tests.
3. **Phase 2 — engine/BFF/risk vertical slice (landed).** Added dispatcher, ingestor, bridge,
   mark, expiry and liquidator binaries; `delivery_flow.rs`, `Product::Delivery` target and native
   `/delivery/v1`; inverse BFF freeze/economics, contract-status/mark gates and quickstart lab
   bridge/orders. The mark currently equals the index (live Binance spot quote, or `mockIndex`
   in offline mode; live failures are unhealthy) and keeps the rolling settlement window.
4. **Phase 3 — expiry/listing/control plane (landed; quarterly planner landed 2026-12-22).** Added worker supervisor,
   `DeliveryLedgerService` CRD/model/render/status/catalog/GUI wiring, cell StatefulSets/services/
   policies and per-cell worker supervisors; added terminal Delivery workspace, delivery targets
   and quickstart catalog entries. `/dapi/v1` compatibility remains deferred.
5. **Phase 4 — hardening (planned/ongoing).** Scale/perf/soak, failure drills, quickstart expiry
   demo, optional `/dapi/v1` adapter, shared-extraction cleanup, documentation and acceptance
   evidence. Delivery `backup --kind delivery-ledger` landed 2026-12-22.

## 11. Open questions and risks

- **Index asset:** BTC/USD vs BTC/USDT proxy; venue adapters/source quorum; cross-site aggregation.
- **Cross margin/hedge mode:** product priority; account-level margin/risk aggregation and
  liquidation of multi-contract portfolios; eventual sharing with coin-margined perp.
- **Settlement waterfall:** confirm insurance+shortfall vs socialized loss across winners;
  negative-balance policy; insurance fund calibration/seed.
- **Margin details:** exact tier table/max leverage per coin; Binance-style open-loss/total-position
  margin hold vs perp order-level hold; maintenance amount rounding; base asset precision.
- **Listing planner scope/timing:** the planner is opt-in via `spec.listing`; ledger contract
  metadata is append-only (`ConfigureContract` ignores existing contract ids), so CR/order-system
  alias rollover takes effect immediately while running-ledger contract rows keep their first
  bootstrap `displayAlias`/`contractType` until a fresh cell or snapshot rebuild. Alias/K-line
  history behavior and delist/retention remain to be validated in live rollover drills.
- **API compatibility:** native `/delivery/v1` vs `/dapi/v1`; auth/rate limits; terminal scope.
- **Liquidation worker coordination:** stop at `ExpiryHalt`; race with expiry cancel/settlement;
  risk-order TTL during close-only.
- **Shared extraction:** when to extract `worker-supervisor`, quorum helpers, mark aggregation;
  avoid coupling release trains.
- **Operational cost:** new CRD/renderer/workers/engine shards/docs; one cell per coin vs sharing a
  cell across coins (collateral assets differ; V1 recommends per coin).
- **Existing code assumptions to re-verify:** perp `validate_engine_order`, `absorb_shortfall`,
  `target_volume`, `SetMarkCheckpoint` band sweep, D21 router postings, BFF freeze/economics,
  snapshot canonical/validate — each must be reviewed for inverse/base-coin semantics rather than
  copied unchanged.

## 12. Related documents

- [`DELIVERY_FUTURES_SURVEY.md`](./DELIVERY_FUTURES_SURVEY.md) — Binance mechanics and comparison.
- [`DELIVERY_FUTURES_REUSE_MAP.md`](./DELIVERY_FUTURES_REUSE_MAP.md) — file-level source-code reuse.
- [`../perp/PERPETUAL_DESIGN.md`](../perp/PERPETUAL_DESIGN.md),
  [`../perp/MARK_PRICE.md`](../perp/MARK_PRICE.md),
  [`../perp/LIQUIDATION_AND_FUNDING.md`](../perp/LIQUIDATION_AND_FUNDING.md),
  [`../../perp_ledger/README.md`](../../perp_ledger/README.md).
- [`../options/OPTIONS_SYSTEM_DESIGN.md`](../options/OPTIONS_SYSTEM_DESIGN.md),
  [`../options/OPTIONS_DAILY_EXPIRY.md`](../options/OPTIONS_DAILY_EXPIRY.md),
  [`../options/OPTIONS_ENGINE_GROUPING.md`](../options/OPTIONS_ENGINE_GROUPING.md),
  [`../../options_ledger/README.md`](../../options_ledger/README.md).
- [`../LEDGER_USER_SHARDING_DESIGN.md`](../LEDGER_USER_SHARDING_DESIGN.md),
  [`../CONTRACT_BILLBOARD.md`](../CONTRACT_BILLBOARD.md),
  [`../MARKET_DATA_DISCOVERY.md`](../MARKET_DATA_DISCOVERY.md),
  [`../ETCD_STORAGE.md`](../ETCD_STORAGE.md), [`../PERFORMANCE.md`](../PERFORMANCE.md).
