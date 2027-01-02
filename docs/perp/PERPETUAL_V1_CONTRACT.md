# Perpetual V1 contract specification — version 1.0

| Field | Value |
|---|---|
| Contract specification | **`perp-v1.0`** (semantic version **1.0**) |
| Signed off | **2026-12-22** (`#46a`; signed-off V1 decisions recorded here) |
| Implementation snapshots | Perpetual ledger **wire v8 / snapshot v9**; independent Raft group and release train |
| Normative product scope | Linear USDT-margined perpetual, isolated one-way margin, USDT collateral, mark-price risk/liquidation |
| Implementation guide | [`perp_ledger/README.md`](../../perp_ledger/README.md) (current commands, reads, flags and tests) |
| Capacity budget | [`PERPETUAL_CAPACITY_BUDGET.md`](./PERPETUAL_CAPACITY_BUDGET.md) (V1.0, published 2026-12-22) |
| Deferred out of V1 | D19 cross/portfolio margin, D15 compliance/user management, hedge mode, inverse/quanto/multi-collateral, dynamic funding/interest curves, remaining user-range migration (`#43e`) |

This is the versioned **product/contract specification** for the perpetual service. It records the
V1 decisions and the normative terms that the implementation and tests enforce. Protocol
serialization and snapshot schema versions are separate release trains: changing this document's
semantic version does not implicitly change wire v8 or snapshot v9, and vice versa.

## Versioning policy

- `perp-v1.0` is the initial signed-off V1 contract specification (2026-12-22). The compiled
  identifier is `matchengine_perp_ledger::V1_CONTRACT_SPEC_VERSION` (`"perp-v1.0"`).
- **Minor** versions add compatible clarifications, capacity-budget updates backed by new
  measurements, or additive append-only API fields that do not change existing V1 semantics.
- **Major** versions change the product/risk contract, client-visible semantics or a normative
  decision (for example margin mode, position mode, contract shape, fee/waterfall policy or
  compatibility guarantees). Such changes also follow the ledger wire/snapshot rollout rules:
  upgrade every voter in the group together or stop the group; never run mixed incompatible
  voters.
- The wire envelope is the shared versioned postcard framing (version byte + postcard body;
  `perp_ledger` wire **v8**). Snapshots are `MRPPSNAP` **v9**; v6/v7/v8 snapshots load, older
  snapshots are rejected. Rolling a consensus-affecting wire/snapshot change requires upgrading
  all voters and the coupled workers/BFF together. Capacity figures are engineering budgets, not
  a multi-host SLA; the published capacity file owns the measured values and split triggers.

## Signed-off V1 decisions (2026-12-22)

| Decision | V1 contract decision | Deferred / follow-up |
|---|---|---|
| **D1** Position/collateral authority | Separate perpetual ledger Raft group owns perp collateral, positions, margin, risk and outbox; the spot ledger is untouched and USDT crosses only through the idempotent bridge. | D19 can reopen unification only if a unified margin requirement is accepted. |
| **D2** Margin mode | Isolated margin per `(user, instrument)` position; a hold for one position is isolated from other instruments. | Cross/portfolio margin (D19). |
| **D3** Position mode | **One-way net position** per `(user, instrument)`: long/short net quantity, partial close, close/flip rules; no hedge-mode `positionSide` state or API guarantee. | Hedge mode is a later major contract change. |
| **D4** Collateral/asset | **USDT-only** quote/settlement collateral with perp `available`/`held` buckets and a reserved spot escrow behind `perp-bridge`. | Multi-asset collateral, USDC/coin collateral and unified accounts. |
| **D5** Contract shape | **Linear, base-quantity** perpetual; contract multiplier **1**; quote and settlement asset are the quote asset; notional = `price × base quantity`; position quantity is signed base units. | Inverse/coin-margined, quanto, dated futures/options, non-unit multiplier. |
| **D6** Index/mark price | Off-ledger mark observation: trimmed multi-venue index and three-reference median (see §3), with source quorum, freshness, source-deviation and mark/index-deviation guards; mark is not clamped; unhealthy/stale/missing marks reject new risk and triggers. | Licensed/multi-site oracle coverage, cross-region failover and external attestation evidence remain lab-limited. |
| **D7** Funding | **8 h default** interval; **1/2/4 h** configurable per instrument with `8/N` normalization; clamped venue rate + interest; one explicit `FundingNotional` per instrument (`Mark` default, `Index` optional, never mixed); cumulative price-weighted index and bounded, resumable 10,000-position sweep chunks; no separate funding fee. | Dynamic premium-index/interest curves and a completed 1M-position resumable sweep drill remain later work. |
| **D8** Liquidation/shortfall | Mark-price partial-first liquidation at the band edge, bankruptcy-price settlement, engine-order ADL counterparties, grouped insurance-vault backstop, then grouped insurance → ADL margin clawback → pro-rata socialized loss; decision records carry the mark/sequence used. | Cross-margin liquidation, dynamic curves and insurance/socialized-loss governance. |
| **D9** Leverage/risk limits | Instrument terms (`max_leverage`, notional `margin_tiers`, `max_position`, `max_order`, `price_band_bps`, mark age/deviation limits) are replicated and enforced before/at apply; worst-case tier prices new/increased risk; fill-time margin recheck marks a post-fill breach liquidation-eligible. V1 has no protocol-level global open-interest cap; operator listing/risk policy bounds exposure. Default instrument template: 20× max leverage, 1% maintenance margin, 500 bps price band/mark-deviation, 5 s mark age. | Production leverage-tier schedules are per-listing operator policy; adding a global OI cap is an additive config/wire extension if required. |
| **D10** Reduce-only enforcement | Risk-layer reservation: derived `(user, instrument, side)` open-volume index reserves sibling reduce-only orders and triggered conditionals; placement/amend/trigger reject projected flips; the fill path rechecks a flip for a live order before mutation. Engine sees a normal reduce-only order; no engine-native flag in V1. A late fill on an already-terminal order settles volume/position without reopening it, including reduce-only orders. The 2027-01-02 router incident is race evidence that a live reduce-only order can be over-filled by the engine after another order reduces the position; that page remains fail-closed. | Engine-native position-aware reduce-only matching remains the follow-up to remove the match-time race; terminal-order recovery is implemented. |
| **D11** Ordering/sharding | User-range cells aligned with spot/order-system, engine per symbol; one cell is the V1 default; cross-cell fills use two idempotent postings with per-cell clearing and close-only completeness contract. Static two-shard slice is landed; migration/router journal/fencing remain deferred with `#43e`. | Enable user-range scale-out only at the capacity trigger; never add a second active writer before the migration protocol lands. |
| **D12** Performance target | V1 verified envelope: **1M open positions per cell**, fill apply p99 below the 10 µs/fill entry target (measured ~1.1–1.6 µs), 100k decision drill SLO **p99 ≤ 50 µs / drain ≤ 2 s**; indices/pages keep reads O(rows), not O(cell). `100k fills/s per cell` remains a scale target pending multi-host/fabric evidence (`#10`), not a V1 single-host guarantee. | Capacity budget and 80% split trigger in [`PERPETUAL_CAPACITY_BUDGET.md`](./PERPETUAL_CAPACITY_BUDGET.md). |
| **D13** Release/versioning | Independent perp ledger wire **v8** / snapshot **v9** and release train; separate `PerpLedgerService`, spot ledger untouched; v6/v7/v8 snapshots load, older rejected; mixed incompatible voters are unsupported (upgrade all voters together or stop the group), and consensus-affecting changes roll the coupled workers/BFF with the voters. | Future schema changes get their own explicit version bump/release gate. |
| **D14** Fee policy | Per-instrument `maker_fee_rate`/`taker_fee_rate`; ledger engine order fee rates are pinned to zero because the ledger computes/charges exact fees from its replicated spec; no funding fee; `liquidation_fee_rate` is charged on liquidation close and folded into the liquidation delta/insurance waterfall; fees post to the `Fee` account. | Production maker/taker tier or rebate schedules are per-listing business policy; no protocol fee-tier auction in V1. |
| **D15** Compliance/reporting | **Deferred/postponed with user management** (jurisdiction, KYC, retention, surveillance, tax, private-data isolation). It does not block technical V1 sign-off but must be resolved before public user-facing launch. | Postponed until the identity/user-management service exists. |
| **D16** API/UI scope | V1 client contract is the native `/api/v1` perp state/positions/conditionals/wallet-transfer/order routes, the documented `/fapi/v1` subset, public mark/funding/index/market-data feeds and the private user stream (see §7); terminal exposes positions, conditionals, wallet/bridge and risk/mark panels. | Advanced/combo order types, full Binance account/leverage/margin-mode parity and missing `/fapi/v1` aliases are later additive work. |
| **D17** Chart of accounts | Replicated accounts: `User` available/held buckets, `External`, `Clearing(asset)`, `Funding(asset)`, `Fee(asset)`, `Insurance(pool)`; every fill, funding settlement, fee, liquidation and insurance/ADL/socialized-loss posting is double-entry and zero-sum per asset; no off-ledger PnL. | Governance/accounting extensions for cross-margin or multi-collateral. |
| **D19** Cross-product margin | **Deferred out of V1**: separate perp and spot accounts; portfolio/unified margin is not promised by this spec and must be defined before pro/market-maker launch. | P3 deferred follow-up; adjusts the shared cross-product risk model when scheduled. |
| **D18** Bridge/escrow | Idempotent `perp-bridge` and durable perp transfer table; reserved spot escrow user via existing spot `Deposit`/`Withdraw` with namespaced refs; spot wire/snapshot untouched; reconciliation gates new non-reduce-only risk (`bridge_not_backed`) while cancels/reductions continue. | — |
| **D20** Mark transport/WAL budget | Mark is an off-ledger observation, never a ledger tick stream: normal placements/fills carry **zero mark bytes**; risk/trigger/liquidation decisions carry `decision_id`, position/order sequence, `mark_epoch`, `mark` and evidence; funding commands carry the cumulative index; optional coarse `SetMarkCheckpoint` (worker default ~60 s) backs reads/restart and sweeps out-of-band risk-increasing orders (never reduce-only). No claim that the ledger orders mark observations against fills. | External oracle attestation and licensed-source evidence remain open/lab-limited. |
| **D21** Event routing | One-cell V1 uses multi-target coalescing `PerpIngestorSet`; sharded cells use the append-only `(target, engine_sequence, cell)` binding log and D21 `PerpRouter`, applying same-cell pages atomically and splitting cross-cell fills into two idempotent `ApplyPerpPostings`; unbound past grace/rejected/expired pages close the target on every cell until operator reconciliation. | Remaining migration/router journal pieces deferred with `#43e`. |
| **API scope** | V1 is the native ledger/BFF contract documented in [`docs/API_REFERENCE.md`](../API_REFERENCE.md#4-perpetual-bff) and [`perp_ledger/README.md`](../../perp_ledger/README.md); endpoints outside §7 are not part of the V1 compatibility promise. | Additive aliases and advanced order types may land without a major spec bump only if existing routes remain compatible. |

## 1. Instrument and contract terms

`InstrumentSpec` is replicated and immutable while configured (`ConfigureInstrument` is idempotent
for an existing instrument id). Its normative fields are:

- identity/engine mapping: `instrument_id != 0`, `target`, `symbol_id`;
- assets: `base_asset`, `quote_asset`, `settlement_asset` (V1 USDT linear: quote = settlement);
- precision: positive `price_tick`, `qty_step`; prices and volumes on intents must be exact
  multiples (checked before holds/intents and at apply);
- risk: `max_leverage > 0`, `margin_tiers` (`max_notional`, `max_leverage`,
  `maintenance_margin_rate` in `[0, 1)`), `max_position > 0`, `max_order > 0`, `price_band_bps`;
- mark guards: `max_mark_age_ms`, `max_mark_deviation_bps`, `insurance_pool`;
- funding: `funding_interval_ms`, `funding_notional` (`Mark` or `Index`), `funding_rate_cap`,
  `interest_rate`;
- fees: `maker_fee_rate`, `taker_fee_rate`, `liquidation_fee_rate`.

The bootstrap JSON contract uses camelCase (`instrument`, `target`, `symbolId`, `base`, `quote`,
`priceTick`, `qtyStep`, `maxLeverage`, `makerFee`, `takerFee`, `maxPosition`, `maxOrder`,
`maintenanceMargin`, `priceBandBps`, `insurancePool`, `fundingIntervalMs`, `fundingRateCap`,
`interestRate`, `liquidationFeeRate`, `maxMarkAgeMs`, `maxMarkDeviationBps`). Control-plane
defaults are 20× max leverage, 1% maintenance margin, 500 bps price band, 500 bps mark deviation,
5 s mark age, 8 h funding interval and 1% funding-rate cap; every value is operator-configurable
per listed instrument.

## 2. Position, margin and PnL (D2/D3/D5/D9)

- One position per `(user, instrument)`: signed base `size`, `entry_price`, isolated `margin`,
  `realized_pnl`, `funding_index`, `liquidation_price`, `state`, `opened_seq`, `updated_seq`.
- Long increases with buys; sells reduce then flip only when not reduce-only and when the flipped
  position passes projected margin/limits; realized PnL is booked on reduced quantity and the
  remainder keeps entry price. Full close releases the entire isolated margin claim; partial
  close releases margin proportionally; reduce-only can never flip.
- Initial margin is `notional / leverage` using the **worst-case tier** for the order's notional
  and `leverage <= max_leverage`, rounded up to settlement precision; a worst-case non-negative
  fee reserve is held with the margin. Worst-case fee reserve uses `max(maker_fee_rate,
  taker_fee_rate)`. At apply, fills debit/move margin and settle fees/PnL/funding exactly.
- Maintenance margin tier is selected by mark notional; `health = equity / maintenance_margin`
  (maintenance margin zero means no maintenance breach); long liquidation price
  `(P×q - M + F) / (q×(1 - mmr))`, short `(M + P×q - F) / (q×(1 + mmr))` using the same 18-scale
  checked arithmetic and maintenance tier. Any overflow/rounding failure rejects rather than
  wraps.
- Fill-time recheck: a fill whose post-fill equity breaches maintenance makes the position
  liquidation-eligible; it is not retroactively rejected. New/increased risk requires fresh,
  healthy mark and (when a limit price is present) price within `price_band_bps` of mark.
- Instrument `max_position` (projected absolute base position) and `max_order` (base volume) are
  enforced on placement/amend/fill; the global OI cap is not a v1 consensus field (D9).

## 3. Index, mark and price bands (D6/D20)

`perp-mark` aggregates independent venue quotes off-ledger. A quote is fresh when index/bid/ask are
positive, `ask >= bid`, and its age is within `max_mark_age_ms`. The index is the median of fresh
indices after dropping quotes deviating from the raw median by more than
`max_source_deviation_bps`; fewer than the configured `min_sources` accepted sources makes the
view unhealthy. With accepted sources and medians over bid/ask/last/funding:

```text
mid      = (median(bid) + median(ask)) / 2
basis    = mid - index
ema      = ema_prev + (basis - ema_prev) * alpha              # alpha = 0.2
P1       = index + ema
P2       = index * (1 + funding_rate * min(next_funding - now, interval) / interval)
P3       = median(median(bid), median(ask), median(last))
mark     = median(P1, P2, P3)
```

The mark is **not clamped** to the order band. If `|mark - index| / index > max_mark_deviation_bps`
(or any guard fails), the view publishes `healthy=false` with a reason; risk-increasing BFF
placements, triggers and liquidator decisions are rejected/halted until healthy and fresh. Resting
risk-increasing orders outside the band are swept on a coarse checkpoint; reduce-only orders are
never swept. Mark ticks never enter the ledger log; only decisions and an optional coarse
`SetMarkCheckpoint` do (D20).

## 4. Funding (D7)

- `perp-funding` computes at each boundary:
  `rate_8h = clamp(venue_funding_rate + interest_rate, -funding_rate_cap, +funding_rate_cap)`;
  `rate = rate_8h × settle_interval / 8h` (8/N normalization; default interval 8 h, 1/2/4 h
  configurable); `basis_price` is `mark` for `FundingNotional::Mark` (default) or `index` for
  `FundingNotional::Index`; `I_next = max(0, I_prev + basis_price × rate)`.
- Funding is quote per base; a position settles `size × (I_next - funding_index)` against isolated
  margin on sweep/chunk or before changing size at a fill. Positive rate makes longs pay shorts.
  The ledger drives resumable `BeginFundingSweep` / `SettleFundingChunk` (chunk default 10,000,
  clamp 1..=10,000, idempotent by `(instrument, funding_epoch, chunk_id)`) / `EndFundingSweep`.
- A payer is capped at its isolated margin; any funding-account shortfall is covered at
  `EndFundingSweep` by grouped insurance → ADL margin clawback → pro-rata socialized loss. No
  separate funding fee is charged; the venue rate plus instrument interest is the V1 funding
  policy (dynamic premium curves are deferred).

## 5. Liquidation, ADL and insurance (D8/D17)

- `perp-liquidator` reads a fresh healthy mark and bounded risk page; partial-first target volume
  `x = q × (1 - equity / (target_health × maintenance_margin))`, rounded up to step and capped by
  position, `max_order`, `max_fraction` and worker budgets.
- `StartLiquidationAuction` validates epoch/mark/position sequence/health/volume, computes
  bankruptcy price (`long: entry - (margin - accrued_funding)/q`, `short: entry + (margin -
  accrued_funding)/q`), and creates an outbox reduce-only IOC at the mark band edge plus
  engine-order ADL counterparty orders at bankruptcy price (profitable opposite side ranked by
  leveraged PnL) and an insurance-vault backstop for residual, all in order. The order volume is
  capped by position size minus existing user reduce-only open volume; a fully covered position
  rejects with `decision_conflict` and retries later. Every decision has deterministic
  `decision_id` idempotency, rejects stale `mark_epoch`/`position_seq`, and is stored with its
  decision-time mark/bankruptcy evidence. `StartLiquidation` remains the compatibility non-auction
  path.
- Liquidation fills settle at current equity: `settlement_pnl = -released_margin`,
  `delta = actual_pnl - settlement_pnl - liquidation_fee`. Surplus goes to the grouped insurance
  pool via clearing; deficit is absorbed by insurance pool, ADL clawback and pro-rata socialized
  loss in that order, with any unallocated bad debt reported. Liquidation fee is
  `price × closed_volume × liquidation_fee_rate`. Grouped `insurance_pool` ids share capital
  across instruments selecting that pool; pool balance is replicated and can be seeded by
  `FundInsurance`. A canceled/unfilled backstop/auction returns its hold to the pool.
- The ledger owns all risk/accounting; the worker only proposes decisions. A target close-only
  gate (`SetTargetStatus`) rejects new non-reduce-only risk while allowing cancels/reductions
  until operator clearance; D21 cross-cell failures raise the same gate.

## 6. Accounts, fees and bridge (D14/D17/D18)

- Chart of accounts: `User(user)` available/held USDT, `External`, `Clearing(asset)`,
  `Funding(asset)`, `Fee(asset)`, `Insurance(pool)`. Every state-changing command preserves
  zero-sum per asset; reads expose balances and reconciliation cannot rely on off-ledger PnL.
- Fills charge `maker_fee_rate`/`taker_fee_rate` from the fill/ledger spec (engine order model fee
  rates are zero on the perp path); fees post to `Fee(asset)`. Liquidation fees enter the
  liquidation delta/insurance/waterfall accounting. No funding fee. Fee tiers/rebates are
  per-listing instrument configuration, not a protocol auction.
- `perp-bridge` uses `BeginBridgeTransfer`/`AdvanceBridgeTransfer`/`FailBridgeTransfer` with
  idempotent transfer ids and a durable transfer table; spot legs call existing spot
  `Deposit`/`Withdraw` with namespaced external refs, so spot remains wire/snapshot untouched.
  `SetBridgeBacking` records `spot_escrow` vs perp liability; any under-backed asset rejects new
  non-reduce-only placements/amends/triggers with `bridge_not_backed` (`503`/BFF error) while
  reduce-only/cancel paths continue. Pending/failed/stuck transfers are visible to operators.
- Intent/outbox: `PlacePerpIntent` reserves margin+fee, creates order + outbox; `CancelPerpIntent`,
  `AmendPerpIntent`, `BindPerpOrder`, `ConfirmAmend`, `RejectAmend`, `AckAmendDispatch`,
  `RejectPerpOrder`, `CancelPerpOrder`, `ExpirePerpOrder` and `PlacePerpConditional`/
  `CancelPerpConditional`/`TriggerPerpConditional` follow the implementation contract in
  `perp_ledger/README.md`; dispatcher is the sole engine writer with replicated lease/claim.
  `Amended` events confirm pending amend terms; a fill ordered before the amend settles old terms;
  late fills on terminal orders settle deterministically without reopening. Conditional TP/SL is
  mark-triggered (`TriggerSource::Last` is rejected; engine stops stay engine orders).

## 7. API scope (D16)

**Included in V1:** native BFF perp routes (shared `/api/v1` order/state shapes plus perp route
set in [`docs/API_REFERENCE.md`](../API_REFERENCE.md#4-perpetual-bff)):

- `GET /api/v1/perp/positions`, `POST/GET/cancel /api/v1/perp/conditional(s)`, `/api/v1/state`
  perp block, `POST /api/v1/wallet/transfer` spot↔perp bridge, `/api/v1/assets` and `/api/v1/orders`
  with perp fields (`leverage`, `reduce_only`, base-volume limit/market, conditional tickets);
- `/fapi/v1/order` `POST/DELETE/GET` (`newOrderRespType=ACK|RESULT|FULL`, `waitMs` 0..=2000,
  `origClientOrderId`), `DELETE /fapi/v1/allOpenOrders`, `GET /fapi/v1/allOrders`,
  `/fapi/v1/userTrades`, `/fapi/v1/income`, `/fapi/v1/positionRisk`, `/fapi/v1/exchangeInfo`,
  `/fapi/v1/listenKey` `POST/PUT/DELETE`;
- public market data: `premiumIndex`, `indexPriceKlines`, `markPriceKlines`, `fundingRate`,
  `openInterest`, `depth`, `trades`, `historicalTrades`, `aggTrades`, `klines`, `ticker/24hr`,
  `ticker/bookTicker`, `listenKey` and mark/index/trade/book/depth/kline WebSocket streams
  (`<symbol>@markPrice`, `@markPrice@1s`);
- private stream (`/api/v1/private/stream` or `/private/stream`) with balances, normalized
  `ORDER_TRADE_UPDATE`/`ACCOUNT_UPDATE`, match events, positions, conditionals, transfers and risk;
- internal `LedgerApi` gRPC commands/reads listed in [`perp_ledger/README.md`](../../perp_ledger/README.md):
  `ConfigureInstrument`, collateral credit/debit, perp intents/conditionals/amend/bind/reject/
  expire, `ApplyPerpEvents`/`ApplyPerpPostings`, `SetTargetStatus`, bridge commands, `SetMarkCheckpoint`,
  funding sweeps, `StartLiquidation`/`StartLiquidationAuction`/`FundInsurance`, `ClaimOutbox`/
  `Batch`, and the bounded typed/JSON read surface (`GetUserState`, positions, risk, funding,
  insurance, conditionals, decisions, triggerable, bindings, postings, bridge, outbox, stats).
  `perp_ledger` read admission is per-cell (default 256 concurrent / 4,096 units / 100,000
  units/s), returning `RESOURCE_EXHAUSTED`/`429 perp_read_budget`.

**Explicitly outside V1 compatibility promise:** stopped/trailing/pegged/iceberg/quote-volume/
GTD-engine-intent shapes on the perp intent path (TP/SL are ledger conditionals), combo/strategy
and advanced order types, full Binance `/fapi` account/leverage/margin-mode/position-mode/
commission-rate/force-orders/open-orders/my-trades aliases and any user-management/auth surface
(D15 postponed). Existing routes remain compatible; additive aliases can land without changing
this V1 contract.

## 8. Ledger transport, persistence and rollout (D13/D20/D21)

- API envelopes use versioned postcard payloads inside gRPC `bytes` fields; `WireCodec` framing is
  version **8** (`perp-ledger`) and nothing in this contract changes the shared `ledger-kit` wire
  shape. Requests/responses are bounded/budgeted; request payloads use pooled zero-copy `Bytes`
  and handlers reuse buffers per `#41c`.
- State machine writes one deterministic ordered perp log; snapshots are `MRPPSNAP` **v9**
  (`--snapshot-logs` default 100,000; periodic timer default 30 min; configurable
  `--max-snapshot-bytes` default 256 MiB). Normal commands read no clock/network; time, mark,
  epoch and evidence travel in commands. Decision replay applies stored decisions, never a live
  mark; duplicate decisions/events are idempotent; stale sequences/epochs reject before mutation.
- Rollout rules are part of the contract: upgrade every voter together (or stop the group) for any
  consensus-affecting wire/snapshot change, and roll the coupled workers/BFF with it; no mixed
  incompatible voter set. Retain/archive terminal records per the published capacity budget;
  snapshot/restore and backup drills are in [`docs/RUNBOOK.md`](../RUNBOOK.md) and the ledger README.

## 9. Deferred items (not V1 blockers)

- **D19** cross-product/portfolio margin and unified accounts (P3 deferred; revisit before
  professional/market-maker launch).
- **D15** compliance, KYC, jurisdiction, tax, surveillance, private-data isolation (postponed
  with user management; resolve before public user-facing launch).
- Hedge mode, inverse/coin-margined/quanto/multi-collateral contracts, dynamic funding/interest
  curves and insurance/socialized-loss governance (future major contract changes).
- Remaining user-range router journal/migration/fencing (`#43e` deferred under the shared ledger
  scaling design); two-cell scale-out only at the capacity budget trigger.
- External oracle licensed/multi-site evidence and cross-region attestation (#46c lab-limited).
