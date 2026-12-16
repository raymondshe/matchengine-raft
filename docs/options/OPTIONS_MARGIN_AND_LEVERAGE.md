# Options margin and writing leverage

**Status:** implemented V1 slices, 2026-12-09 (design document). The ledger-side margin model is implemented in
[`options_ledger/`](../../options_ledger/README.md): stress IM/MM from the risk checkpoint, policy
leverage caps, premium/IM holds, margin quotes and settlement releases. The off-ledger
`options-pricer`/risk service is implemented as well: it computes the stress IM/MM per contract,
publishes the replicated checkpoint and serves the chain. The options BFF (#49) exposes the exact
stress quote at `/options/v1/margin/quote` and through the signed `/eapi/v1/marginAccount` and
order routes, so a client can size a short before creating the intent. This document specifies how
an options writer posts margin and how much leverage the product can offer. It is the detailed
companion to [`OPTIONS_SYSTEM_DESIGN.md`](./OPTIONS_SYSTEM_DESIGN.md) §2.5 and §4.4.

**Scope:** European, cash-settled, single-leg options on one ETF/fiat underlying, using **QQQ/USD**
as the reference example: **USD** premium, settlement and collateral, 100 shares per contract. The
same model supports crypto underlyings and USDT through the explicit asset fields. Buying an option
is paid in full. **Selling (writing) an option may use margin**, with a conservative stress
requirement and a policy leverage cap. Portfolio/SPAN margin and cross-product collateral remain
later phases.

---

## 1. Decisions

| Decision | V1 shape |
|---|---|
| Margin base | **Underlying notional**, not premium: `N = max(S, K) × multiplier × contracts` |
| Long options | Premium paid in full; no margin, no leverage, no liquidation |
| Short puts | Cash-secured mode (full strike collateral) or margin mode |
| Short calls | **Margin mode only**; a quote-asset-only "cash-secured" naked call is not riskless, and covered calls need the underlying asset (later) |
| Account model | One quote-asset options margin account per user/underlying (USD for QQQ/USD); requirements are summed per position with **no spread/offset recognition in V1** |
| Initial margin | `IM = max(1.1 × worst stress loss, im_floor × N, N / leverage_cap, fee buffer)` |
| Maintenance margin | `MM = max(0.8 × worst stress loss, mm_floor × N)` |
| Leverage | Policy cap: **5× standard**, **8× approved market maker** (proposed; tune before launch); effective leverage is usually lower because the stress requirement binds |
| Health | `health = margin_equity / MM`; close-only at `health ≤ 1.25`, liquidation at `health ≤ 1` |
| Liquidation | Reduce-only IOC/auction at the mark band, then insurance-pool backstop; socialized loss later |
| Portfolio/SPAN | Later; the V1 model is deliberately conservative and does not net spreads |

The key point: **a deep out-of-the-money option can have a tiny premium and a large notional.** Margin
must be based on the underlying/strike notional and stress loss, never on the premium. Pricing
leverage off premium would imply 100×+ leverage on a cheap option.

Collateral enters the options margin account in the target quote asset (USD for QQQ/USD, USDT for
crypto) through the existing spot→options bridge. Spot and perp positions are not accepted as
collateral in V1; cross-product collateral is a later aggregator feature.

---

## 2. Why premium is not the margin base

Illustrative QQQ/USD option: spot `S = 500`, strike `K = 450`, 30 days, IV 25%, one contract =
**100 shares** (`m = 100`). The put premium is about **$106.60 per contract**, while the notional
`N = max(S,K) × 100` is **$50,000**.

| Base | Requirement (USD) | Interpretation |
|---|---|---:|
| Premium | 106.60 | ~469× on premium; not an offered margin basis |
| Strike/max loss (cash-secured put) | 45,000 | Fully collateralized against `S = 0` (1× risk leverage) |
| Stress initial margin (margin mode, 8× cap) | 6,250 | 8.00× on the $50,000 spot notional |
| Stress initial margin (standard 5× cap) | 10,000 | 5.00× on the $50,000 spot notional |

The premium is compensation for risk, not collateral. The margin model uses the option value under
adverse scenarios and the underlying notional.

---

## 3. Margin modes

| Mode | Products | Requirement | Leverage | Liquidation |
|---|---|---|---:|---|
| **Cash-secured put** | short put | `K × multiplier × contracts` + fees | 1× | Not liquidated; fully collateralized to `S = 0` |
| **Margin** | short put/call | Stress `IM`/`MM` below | 1×…policy cap | Yes |
| Covered call | short call + underlying | Underlying asset + tail reserve | n/a | Later (requires cross-collateral) |
| Portfolio/SPAN | multi-leg | Scenario netting | Policy | Later |

- Cash-secured puts are useful for users who do not want liquidation risk. The ledger holds the
  strike notional; the premium is credited normally.
- A quote-asset-only cash-secured **call** is not offered: the loss is unbounded above the strike. A short
  call requires margin mode (stress + position limits + liquidation). A covered call needs the
  underlying asset and is a later cross-collateral feature.
- Long options are always paid in full. Their mark value is displayed for PnL but is **not** accepted
  as margin collateral in V1; using a long option as collateral is a portfolio-margin feature.

---

## 4. Margin formulas

### 4.1 Notation

| Symbol | Meaning |
|---|---|
| `S` | Underlying index/mark price in the quote asset (USD for QQQ/USD) |
| `K` | Strike |
| `T` | Time to expiry in years |
| `σ` | Implied volatility for the contract |
| `m` | Contract multiplier (base units per contract) |
| `q` | Number of contracts (positive) |
| `V(S,K,T,σ)` | Black-Scholes/Black-76 option value per base unit |
| `N` | Margin notional = `max(S, K) × m × q` |
| `L_max` | Policy leverage cap |
| `IM`, `MM` | Initial and maintenance margin |

`Fixed` integers are used for money and quantities in ledger state. The stress valuation is
computed off-ledger by `options-risk` and submitted as a replicated checkpoint (§7), so `apply`
never performs floating-point Black-Scholes.

### 4.2 Stress loss

For a short position, the current liability is `V0 = V(S,K,T,σ) × m × q`. For each scenario `j`:

```text
S_j   ∈ { S × (1 - stress_spot), S × (1 - stress_spot/2), S,
          S × (1 + stress_spot/2), S × (1 + stress_spot) }
σ_j   ∈ { σ, σ + stress_vol }
T_j   ∈ { T, max(0, T - 1 day) }
loss_j = max(0, V(S_j,K,T_j,σ_j) × m × q - V0)
worst_loss = max_j loss_j
```

The QQQ/USD example uses `stress_spot = 20%` and `stress_vol = 10` points. Crypto profiles can be
wider (for example 30% / 25 points); the grid is an `OptionsRiskPolicy` field, not a code constant.

- A short call uses the up-move scenarios; a short put uses the down-move scenarios. The full grid
  is evaluated per position; V1 sums the per-position requirements and does not net a mixed
  account.
- Volatility-up is the adverse direction for a short option. Volatility-down is favorable and is
  not needed for the margin maximum.
- Time decay is generally favorable to a short option; the one-day-less scenario captures expiry
  gamma and pin risk. The risk service may add an expiry-day scenario with the stressed spot.
- The scenario grid and buffers are policy fields, not constants in code.

### 4.3 Initial and maintenance margin

```text
IM_pos = ceil(max(1.10 × worst_loss, im_floor_rate × N, N / L_max, fee_buffer))
MM_pos = ceil(max(0.80 × worst_loss, mm_floor_rate × N))
```

Proposed defaults:

| Parameter | Value |
|---|---:|
| `im_floor_rate` | 10% of `N` |
| `mm_floor_rate` | 8% of `N` |
| `im_buffer` | 1.10× worst stress loss |
| `mm_buffer` | 0.80× worst stress loss |
| `stress_spot` | 20% for the QQQ/USD example (crypto profiles may use 30%) |
| `stress_vol` | +10 points for the QQQ/USD example (crypto may use +25) |
| Time stress | one day less / expiry-day pin |
| Standard leverage cap | 5× |
| Market-maker leverage cap | 8× |
| Fee buffer | two expected fee charges, rounded up |

The **effective leverage** is `N / IM_pos`. It is always at or below `L_max`; the stress requirement
can make it lower. The user's requested leverage is a ceiling:

```text
IM_required = max(IM_pos, N / requested_leverage)
effective_leverage = N / IM_required
```

If `requested_leverage > L_max`, reject the order. If the stress requirement is higher than the
requested leverage implies, the ledger holds the larger amount and the ticket shows the lower
effective leverage.

### 4.4 Account aggregation and health

V1 sums requirements; it does not net spreads or recognize hedges:

```text
IM_total = Σ IM_pos over margin-mode short positions
MM_total = Σ MM_pos over margin-mode short positions
cash = available + held
margin_equity = cash - Σ short_liability(mark)
health = margin_equity / MM_total          (no margin-mode shorts => healthy)
free_margin = min(available, margin_equity - IM_total)
```

Cash-secured puts are fully collateralized and are excluded from `IM_total`/`MM_total`; they cannot
be liquidated for mark-to-market losses.

- `short_liability(mark) = mark × m × q` for each short.
- Long option mark value is excluded from `margin_equity` in V1 (no cross-collateral). It is still
  shown in the account's total PnL.
- If `free_margin < new IM`, a new/increasing short is rejected; reduce-only orders are allowed.
- `health ≤ 1.25` moves the account to **close-only**; `health ≤ 1` starts liquidation.
- The ledger's `available`/`held` buckets are the cash authority; `margin_equity` is the risk view
  derived from those buckets and the current mark.

A single-position account can display an indicative liquidation price by solving
`margin_equity(S_liq) = MM(S_liq)` with the same stress model. A multi-position account displays
account health and the stress table; there is no single liquidation price.

### 4.5 Worked examples

Assumptions: QQQ/USD spot `S = 500`, 30 days, IV 25%, `r = 0`, one contract = **100 shares**
(`m = 100`), `stress_spot = 20%`, `stress_vol = 10` points, `im_floor = 10%`, `mm_floor = 8%`,
`im_buffer = 1.10`, `mm_buffer = 0.80`, `N = max(S,K) × 100`. Figures are illustrative USD amounts
and will change with the mark, surface and policy.

| Contract | Premium (USD) | Worst stress loss (USD) | `N` | IM @5× | Eff. lev | IM @8× | Eff. lev | MM |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Short 400 put | 0.82 | 1,573 | 50,000 | 10,000 | 5.00× | 6,250 | 8.00× | 4,000 |
| Short 450 put | 106.60 | 5,131 | 50,000 | 10,000 | 5.00× | 6,250 | 8.00× | 4,105 |
| Short 500 put | 1,429.36 | 8,589 | 50,000 | 10,000 | 5.00× | 9,448 | 5.29× | 6,871 |
| Short 500 call | 1,429.36 | 8,639 | 50,000 | 10,000 | 5.00× | 9,503 | 5.26× | 6,911 |
| Short 550 call | 160.49 | 5,427 | 55,000 | 11,000 | 5.00× | 6,875 | 8.00× | 4,400 |
| Short 600 call | 6.86 | 2,354 | 60,000 | 12,000 | 5.00× | 7,500 | 8.00× | 4,800 |

At the 5× cap, an account that deposits only the initial margin starts around `IM / MM` = 1.4–2.5×
maintenance cover; at 8× the deep out-of-the-money rows sit near 1.4–1.6×. A 20% adverse move plus a
volatility spike brings the at-the-money rows to close-only/liquidation; that is intentional. Market
makers get the 8× cap only on approved accounts with tighter position and open-interest limits.

---

## 5. Leverage policy and limits

`OptionsRiskPolicy` owns the parameters; the risk service and ledger read the replicated policy.

| Field | Purpose |
|---|---|
| `max_leverage_standard`, `max_leverage_market_maker` | Policy caps (5× / 8× proposed) |
| `im_floor_rate`, `mm_floor_rate` | Percentage floors on `N` |
| `stress_spot_up`, `stress_spot_down`, `stress_vol_points`, `stress_time_days` | Scenario grid |
| `im_buffer`, `mm_buffer` | Model-error buffers |
| `max_short_notional_per_account`, `max_short_contracts_per_contract` | Concentration limits |
| `max_short_gamma`, `max_short_vega` | Greek limits per underlying/account |
| `max_open_interest_per_contract` | Listing-level cap |
| `close_only_health`, `liquidation_health` | 1.25 / 1.00 defaults |
| `liquidation_penalty`, `insurance_fee_share` | Insurance-pool funding |
| `max_risk_age_ms` | Stale checkpoint rejection (e.g. 5,000 ms) |

The effective leverage is displayed as:

```text
max_contracts = min(
    position/contract limit,
    floor(free_margin / IM_per_contract),
    open_interest_headroom,
    account_short_notional_headroom / N_per_contract
)
```

The BFF must show both the **requested leverage** and the **effective leverage**; the latter can be
lower. A leverage request never bypasses the stress requirement or the position limits.

---

## 6. Ledger accounting and order flow

### 6.1 State

`OptionAccount` gains margin fields:

```text
OptionAccount(user, asset) -> available / held
OptionMarginAccount(user, underlying, asset) ->
    margin_tier (standard|market_maker), margin_mode, im_total, mm_total,
    margin_equity, health, risk_epoch
OptionPosition(user, contract) ->
    long/short, contracts, premium cost basis, mark, unrealized/realized PnL,
    margin_mode, requested_leverage, im_per_contract, mm_per_contract,
    initial_margin, maintenance_margin, health, risk_epoch
OptionRiskCheckpoint(underlying, underlying_price, epoch, marks[contract], ts)
OptionRiskDecision(decision_id, user, position_seq, risk_epoch, action, evidence)
OptionInsurancePool(asset) -> balance
OptionBackstopAccount(asset) -> balance/positions (internal clearing entity)
```

`margin_tier` is assigned by the market-maker program/operator; users default to `standard`.
`OptionIntent` carries `margin_mode`, `requested_leverage`, `max_initial_margin` and
`expected_risk_epoch`. `OptionOutbox` remains the sole engine-write path.

### 6.2 Place a short

1. The BFF calls the ledger's local `QuoteOptionMargin` with user, contract, quantity, side,
   margin mode and requested leverage.
2. The ledger uses the latest `OptionRiskCheckpoint` to return premium estimate, `N`, `IM`, `MM`,
   effective leverage, max contracts and `risk_epoch`.
3. The BFF submits `PlaceOptionIntent` with the quote's `risk_epoch` and `max_initial_margin`.
4. The ledger revalidates: contract trading, risk checkpoint fresh, leverage ≤ policy cap, available
   cash ≥ `IM_required + fees`, no close-only, position/OI limits. `expected_risk_epoch` is accepted
   when it trails the current checkpoint epoch by at most `RISK_EPOCH_ACCEPT_WINDOW` (5) epochs;
   a future epoch or one outside that window rejects with `stale_risk`. The quote is recomputed at
   apply time with the current checkpoint and `max_initial_margin` still caps any margin increase.
   Paid-in-full buys and reduce-only orders ignore the expected epoch (reduce-only sends `0`).
5. The ledger writes the intent/outbox and holds `IM_required` from `available` to `held`; the
   premium is credited when the fill applies.
6. The dispatcher writes the engine order; the ingestor applies fills. A partial fill holds margin
   proportional to the filled quantity; a cancel releases the unfilled hold.
7. A rejected engine order releases the hold and marks the intent terminal.

### 6.3 Mark and risk checkpoints

The `options-risk` service computes the stress surface and per-contract margin values, then submits
a bounded replicated checkpoint:

```text
SetOptionRiskCheckpoint {
  underlying,
  underlying_price,
  epoch,
  ts_ms,
  marks: [{ contract, mark, iv, stress_im_per_contract, stress_mm_per_contract }],
}
```

- Only changed contracts are included; the checkpoint is rate-limited (for example once per second)
  and size-bounded.
- The values are **stress values before the leverage cap and percentage floors**; the ledger applies
  `max(stress_im × q, im_floor × N, N / tier_cap)` and `max(stress_mm × q, mm_floor × N)` per
  position. This lets one checkpoint serve standard and market-maker tiers.
- The ledger validates the stress values are non-negative, `stress_mm ≤ stress_im`, and the mark/IV
  are fresh; an out-of-policy checkpoint is rejected as a whole. The risk service is an internal
  trusted service (service identity/mTLS); the ledger cannot independently recompute Black-Scholes,
  so production runs at least two independent risk replicas that must agree before a checkpoint is
  submitted, and every checkpoint is audited.
- One leader/lease holder submits the checkpoint; epochs are monotonic and the ledger rejects older
  or duplicate epochs, so a deposed risk worker cannot move margin backwards.
- A checkpoint older than `max_risk_age_ms` blocks new risk-increasing orders and liquidation
  decisions; cancels and reduce-only orders remain allowed. A short placement may present an
  `expected_risk_epoch` up to `RISK_EPOCH_ACCEPT_WINDOW` (5) epochs behind the current replicated
  epoch; older or future epochs reject with `stale_risk`.
- The mark checkpoint is also the evidence used by `OptionRiskDecision`; the ledger never recomputes
  Black-Scholes in `apply`.

### 6.4 Margin maintenance

Holding the entry `IM` forever would under-margin a position after a volatility spike. The risk
worker scans accounts with short positions in bounded pages and submits:

- `AdjustOptionMargin { user, decision_id, risk_epoch, target_im }` to top up a hold from available
  cash when the current requirement rises;
- a close-only decision when available cash cannot cover the top-up;
- `LiquidateOptionPosition` when `health ≤ 1`.

The ledger applies these decisions idempotently by `decision_id` and position sequence. A top-up is
a move from `available` to `held`; a release is the reverse. This keeps checkpoint application
bounded: the ledger does not rewrite every position on every mark tick.

### 6.5 Ledger commands

Add to the options ledger gRPC surface:

- `SetRiskPolicy` — replicated stress floors, leverage caps and buffers.
- `SetRiskCheckpoint` — mark/IV/IM/MM batch.
- `margin_quote:<user>:<contract>:...` — local read; leader or follower with a `min_seq`
  barrier.
- `AdjustOptionMargin` — replicated hold adjustment.
- `LiquidateOptionPosition` — replicated forced-close decision with a frozen evidence record.
- `FundInsurance` — seed/fund the insurance pool.

`PlaceOptionIntent`, `CancelOptionIntent`, `AmendOptionIntent`, `ApplyOptionEvents` and
`SettleExpiryBatch` gain the margin fields described above.

---

## 7. Liquidation and shortfall

### 7.1 Trigger

- `health ≤ close_only_health` (1.25): the account can only cancel or reduce risk; new short and
  long opening orders are rejected.
- `health ≤ liquidation_health` (1.00): the risk worker starts liquidation.

### 7.2 Close-out

V1 uses the backstop path directly:

1. `options-risk` proposes `LiquidateOptionPosition` at the worker's execution price (the option
   mark by default, optionally a bounded band-edge premium) after cancelling the user's working
   orders for the contract.
2. The ledger validates fresh epoch/sequence/price-band/health, releases the position margin, pays
   the close cost from available collateral and draws the insurance pool for any uncovered amount.
3. The user's position is closed and a frozen `OptionLiquidation` record carries the mark, execution
   price, bankruptcy price, margin released, insurance draw, shortfall, reason and evidence.
4. If the insurance pool is insufficient, the residual is recorded as a non-negative `shortfall`
   and an operator alert is expected; socialized loss/ADL is a later phase. The ledger never
   silently creates a negative user balance.

The later risk-infrastructure refinement is a reduce-only IOC followed by a flagged auction before
the backstop; it is not required for the V1 waterfall or the no-negative-balance guarantee.

A liquidation penalty (a configurable fraction of the closed notional) funds the insurance pool and
discourages late top-ups:

```text
penalty_assessed = liquidation_penalty × execution_price × multiplier × contracts
penalty_paid     = min(remaining available after cost and fee, penalty_assessed)
```

Only `penalty_paid` is debited from the user and credited to the insurance pool. An unpaid
remainder joins the close-cost/fee deficit and is absorbed by the insurance draw/shortfall
waterfall. The frozen liquidation record stores `penalty_paid` as `penalty`.

### 7.3 Expiry and pin risk

- The expiry worker moves the contract to close-only before cutoff and cancels open orders.
- A short ITM position is cash-settled: the settlement debit is taken from `held` first, then
  `available`; a residual negative equity draws the insurance pool.
- Near-expiry stress uses the expiry-day scenario (spot move with `T = 0`) so gamma/pin risk is
  covered.
- The margin hold is released after settlement; the position and settlement record stay immutable.

### 7.4 Insurance pool

- Quote-asset account owned by the clearing entity (USD for QQQ/USD, USDT for crypto).
- Funded by a policy share of premium/fees and liquidation penalties; seeded before leverage is
  enabled.
- Zero-sum: the pool is a normal ledger account; settlement and shortfall postings balance.
- `/metrics` exposes pool balance, shortfall draws, liquidation count and unfilled auctions.

---

## 8. BFF and terminal UX

The order ticket for **Sell / Write** adds:

- margin mode: **Cash-secured** (puts only) or **Margin**;
- leverage selector 1×…policy cap, with the effective leverage shown after the stress calculation;
- premium received, **initial margin**, **maintenance margin**, fees and max contracts;
- account `free_margin`, `margin_equity`, `health` and the post-trade health;
- a warning when the requested leverage is capped by stress or position limits.

The positions panel shows per position: margin mode, contracts, entry/mark, uPnL, `IM`, `MM`,
effective leverage, health and an indicative liquidation price (single-position accounts) or account
health (multi-position). A **Reduce leverage / Add margin** action transfers the quote asset (USD
for QQQ/USD) from the spot wallet through the existing collateral bridge; it does not place an
option order. The terminal **Wallet** page exposes the same options ledger collateral as a third
account and supports `spot`/`perp`/`options` from/to transfers; perp↔options routes through spot
and requires matching quote assets.

The BFF's `QuoteOptionMargin` read is advisory. The ledger recomputes the quote at apply and
accepts an `expected_risk_epoch` that is at most 5 checkpoint epochs behind the current checkpoint
(the pricer refreshes about every 2 s, so a human-paced quote/submit succeeds); an older or future
epoch rejects with `stale_risk` (BFF kind `options_stale_risk`, `/eapi/v1` reason `risk_stale`).
The terminal shows the quote's age, refreshes it quietly in the background every 4 s, and on a
`stale_risk` rejection re-quotes and retries the submit once, with actionable copy if a second
rejection still occurs.

API mapping: the Binance-compatible `/eapi/v1/order` accepts optional `leverage` and `marginMode`
extensions; `/eapi/v1/marginAccount` and `/eapi/v1/position` expose additive `leverage`,
`marginMode`, `health` and `liquidationPrice` fields; `/options/v1/margin/quote` and
`/options/v1/risk` provide the full native preview. The endpoint/auth/error contract is in
[`OPTIONS_BINANCE_API.md`](./OPTIONS_BINANCE_API.md).

Metrics: `options_risk_checkpoint_age_ms`, `options_im_total`, `options_mm_total`,
`options_margin_health`, `options_effective_leverage`, `options_close_only_accounts`,
`options_liquidations_total`, `options_liquidation_unfilled_total`,
`options_insurance_balance` and `options_insurance_draws_total`.

---

## 9. Failure, replay and invariants

| Failure | Behaviour |
|---|---|
| Risk checkpoint stale/missing | Reject new short/margin-increasing orders; allow fully paid buys, cancel/reduce; alert |
| Quote epoch stale/future | Short rejects `stale_risk` outside the 5-epoch accept window; terminal re-quotes and retries once (buys and reduce-only ignore the epoch) |
| Risk worker down | Existing positions remain; close-only/liquidation waits for a fresh checkpoint; settlement uses the expiry price, not the mark |
| Mark/IV outlier | Risk service rejects the surface; ledger keeps the last accepted checkpoint until it goes stale |
| Duplicate margin decision | Idempotent by `decision_id` and `position_seq`; no double hold/release |
| Partial fill/cancel | Hold/release proportional to filled/unfilled quantity; replay reproduces the same holds |
| Liquidation unfilled | Auction, then backstop/insurance; no negative user balance |
| Expiry settlement shortfall | Draw held, then available, then insurance; record the shortfall |
| Restart | Checkpoints, holds and decisions are in snapshots; the risk worker resumes from the last applied epoch |
| Risk policy change | Replicated policy command; new orders use the new caps; existing positions are rechecked on the next risk pass |

Invariants:

- `held` is always the sum of open margin holds; it never exceeds cash.
- Every short position has `IM ≥ MM` and a policy-valid `im_per_contract`.
- A fill cannot create a short without a corresponding initial-margin hold.
- `IM_total`/`MM_total` equal the sum of position requirements; no hidden offsets.
- Liquidation and settlement are idempotent and zero-sum with the insurance/clearing accounts.

---

## 10. Acceptance gates

| Gate | Evidence |
|---|---|
| Margin math | Call/put stress tables match a reference implementation across strikes, IVs, tenors and rounding |
| Leverage cap | 5×/8× requests reject above the cap; effective leverage is never above the cap; floor/IM buffer binds correctly |
| Quote/apply parity | `QuoteOptionMargin` matches the hold applied by `PlaceOptionIntent` for the same `risk_epoch` |
| Account aggregation | Multiple shorts sum IM/MM; no spread offsets; free margin/health are exact |
| Mark-to-market | A spot/vol shock moves health; close-only at 1.25 and liquidation at 1.00 |
| Liquidation | IOC/auction/backstop/insurance path closes the position; no negative user balance; replay idempotent |
| Expiry | ITM short settlement debits held/available/insurance; hold releases; zero-sum |
| Staleness | Stale checkpoint rejects new short/margin risk; fully paid buys, cancel/reduce still work |
| Restart | Snapshot + WAL reproduces accounts, positions, holds, checkpoints and decisions |

---

## 11. Open decisions

1. **Final stress parameters** — spot/vol/time grid and buffers for the QQQ/USD V1 series; validate
   against historical QQQ moves and listed-option surfaces.
2. **Leverage caps** — 5× standard / 8× market maker, or lower; account-notional tiers.
3. **Account vs isolated** — V1 proposes one quote-asset margin account per underlying with summed
   requirements; per-position isolated margin is the alternative.
4. **Cash-secured calls / covered calls** — requires the underlying asset and cross-collateral; keep
   out of V1.
5. **Liquidation auction vs IOC-only** — auction/backstop is the safer path; IOC-only is cheaper but
   may not close illiquid strikes.
6. **Insurance funding** — fee share, seed size, draw limits and governance.
7. **Mark checkpoint cadence** — 1 s vs event-driven; balance freshness against replicated writes.
8. **Portfolio margin** — later SPAN-like scenario netting across strikes/expiries and cross-product
   collateral.

---

## 12. References

- [`OPTIONS_SYSTEM_DESIGN.md`](./OPTIONS_SYSTEM_DESIGN.md) — component architecture, lifecycle and
  acceptance gates.
- [`OPTIONS_SYSTEM_SURVEY.md`](./OPTIONS_SYSTEM_SURVEY.md) — venue margin survey and O1–O12.
- [`../perp/PERPETUAL_DESIGN.md`](../perp/PERPETUAL_DESIGN.md) — isolated-margin, health,
  liquidation-price and insurance/ADL patterns reused here.
- [`../perp/LIQUIDATION_AND_FUNDING.md`](../perp/LIQUIDATION_AND_FUNDING.md) — auction/backstop and
  shortfall waterfall.
- [`../spot/FEE_DEDUCTION.md`](../spot/FEE_DEDUCTION.md) — fee-asset and exact-notional semantics.
