# Funding and liquidation MVP (#46f)

This is the full workflow MVP for perpetual funding and mark-price liquidation. It verifies the
architecture end to end; the liquidation path now includes engine-order ADL and an insurance
backstop auction at the bankruptcy price.

```text
perp-mark ──live mark──► perp-funding ──Begin/Settle/EndFundingSweep──► perp ledger
    │                                                                      ▲
    └────────────live mark──► perp-liquidator ──StartLiquidation───────────┘
                                                       │
                                              outbox/lease
                                                       ▼
                                          perp-dispatcher ──► engine
                                                                 │
                                          perp-ingestor ◄────────┘
                                                       │
                                                       ▼
                                    position + bankruptcy/insurance/ADL
```

The mark stays off-ledger. Funding commands carry only the cumulative index; liquidation commands
carry the mark epoch, mark and position sequence they used. Normal placements/fills still carry no
mark.

## Funding

### Schedule and math

`perp-funding` reads the live mark view and at each boundary computes:

```text
rate_8h = clamp(venue_funding_rate + interest_rate, -cap, +cap)
rate    = rate_8h * settle_interval / 8h            # 8/N normalization
basis   = mark (FundingNotional::Mark) or index (FundingNotional::Index)
I_next  = max(0, I_prev + basis * rate)
```

A positive rate makes longs pay shorts. The ledger's sweep is the existing price-weighted form:
each position settles `size * (I_next - last_settled_index)` against isolated margin, and the
funding account is the zero-sum counterparty. The worker drives:

```text
BeginFundingSweep { instrument, funding_epoch, funding_index, timestamp_ms }
SettleFundingChunk { instrument, funding_epoch, chunk_id, funding_index, max_positions }*
EndFundingSweep { instrument, funding_epoch }
```

The epoch is the previous epoch + 1. A restart resumes an unfinished sweep from
`funding_sweep.last_chunk + 1`; duplicate chunks are idempotent. The worker uses the instrument
funding interval by default and exposes `--interval-ms` for the lab.

A payer is capped at its isolated margin. If a sweep leaves the funding account negative (an
unpayable payer), `EndFundingSweep` covers the shortfall from the insurance pool, then ADL, then a
pro-rata socialized loss, crediting the funding account. The remaining unallocated amount is
reported by the ledger's balanced accounts as the funding-account residual.

## Liquidation

### Worker proposal

`perp-liquidator` scan each mark tick:

1. Read the live mark and skip the instrument when it is unhealthy, stale or unpublished.
2. `GetLiquidatable(instrument, mark, limit)` returns positions whose liquidation price the mark has
   crossed, nearest first.
3. Re-check `health <= 1`. Size a partial-first close:

   ```text
   x = q * (1 - equity / (target_health * maintenance_margin))
   ```

   rounded up to the quantity step, capped by the open size, the instrument maximum order and the
   worker `--max-fraction`.
4. Submit `StartLiquidation { decision_id, user, instrument, position_seq, volume, mark_epoch, mark,
   reason, evidence }`. `decision_id = hash(instrument, position_seq, mark_epoch)`; a retry reuses
   it, and a fill that changes the sequence produces a new id.

### Ledger decision and order

`StartLiquidation` validates the mark epoch, position sequence, health (or crossed liquidation
price) and volume, computes the bankruptcy price:

```text
long:  bankruptcy = entry - (margin - accrued_funding) / q
short: bankruptcy = entry + (margin - accrued_funding) / q
```

and creates one IOC limit order at the mark-relative band edge
(`mark * (1 ± price_band_bps)`), reduce-only, with an order id in a reserved liquidation namespace.
The order volume is capped at the position size minus open volume already promised to the user's
own reduce-only orders on the closing side; when those orders already cover the whole position the
decision is rejected with `decision_conflict` and the worker retries after they resolve. This keeps
the liquidation IOC from overlapping a user close and tripping the reduce-only fill guard.
The decision record and submit outbox record are written in the same apply. A second decision for a
position with an active liquidation order conflicts; a duplicate decision id is idempotent; a
stale mark/sequence is rejected so the worker re-reads.

The dispatcher is still the sole engine writer. The engine fill flows through `ApplyPerpEvents`
like any other fill. A partial fill leaves the position open; the next scan uses the new position
sequence and either stops (healthy) or escalates (full/backstop). The ledger keeps one runtime
`active_liquidations` entry per position (rebuilt from the order/decision log on restart), so a
10k-position crash scan does not rescan every order per decision.

A coarse `SetMarkCheckpoint` also sweeps resting **risk-increasing** orders whose limit price is
outside the instrument's `price_band_bps` of the new mark. The sweep enqueues the normal
`CancelPerpIntent` outbox record; reduce-only orders are never swept, so a user can still de-risk
during a fast move.

### Bankruptcy settlement and the waterfall

A reduce-only user order cannot over-close a position: placement and amend count
the open volume already promised to sibling reduce-only orders, a triggered
conditional counts the orders created by earlier triggers, and the fill path
rejects a reduce-only fill that would flip the position. TP and SL conditionals
may coexist because the ledger re-checks the live position and the reserved
volume when each one triggers.

A liquidation fill is settled at the position's **current equity**, not the actual fill price and
not a bankruptcy price frozen at decision time:

```text
settlement_pnl = -released_margin
actual_pnl     = pnl(fill)
delta          = actual_pnl - settlement_pnl - liquidation_fee
```

At decision time current equity equals the recorded bankruptcy price. If funding (or another
margin change) lands while the IOC is in flight, the fill uses the updated isolated margin, so the
trader is never charged beyond it and the difference is carried by the waterfall. The decision
record keeps its decision-time `trigger_price` (bankruptcy) for audit. The bounded decision log
pins decisions whose order is still non-terminal, so a delayed liquidation fill always finds its
settlement terms; only settled decisions are evicted.

- `delta > 0`: the pool keeps the surplus (clearing pays the pool).
- `delta < 0`: the deficit is absorbed in order by the grouped insurance pool, profitable positions
  ranked by leveraged PnL (ADL margin clawback), and a pro-rata socialized loss across open margins.
  Every debit credits the clearing account; the unallocated remainder is bad debt returned by
  `absorb_shortfall` (no account is credited for it).

The trader is left whole at current equity (their released margin offsets the current-equity
settlement loss). A better-than-equity fill does not overpay the user; the surplus goes to the
pool. The pool can be seeded with `FundInsurance` (reserved transfer namespace) and accrues
liquidation fees.

### Engine-order ADL and the bankruptcy-price auction

The MVP margin clawback is still the fallback, but the liquidator now submits
`StartLiquidationAuction` (the client method `start_liquidation_auction`). The ledger builds a
single-price auction around the liquidation IOC:

1. It ranks profitable positions on the opposite side through a derived ADL index keyed by
   `(instrument, position side)` and leveraged PnL (`adl_rank`), so a mass scan does not walk
   every position for every decision. The index is updated incrementally on position/margin
   changes; it rebuilds on load or when the checkpoint mark moves more than 1%.
2. It creates one reduce-only engine order per selected counterparty at the **bankruptcy price**
   and inserts them before the liquidation IOC in outbox order. The orders rest at the bankruptcy
   price; the liquidation IOC crosses them. The counterparty realizes the bankruptcy-price profit,
   not the mark profit, so its foregone profit absorbs the deficit. The trader settles at current
   equity and the insurance pool is not charged. The ADL orders are visible in the user's order
   list and carry an `Adl` decision record.
3. If profitable ADL volume is insufficient, the grouped insurance pool funds a backstop order
   owned by the reserved `BACKSTOP_USER` at the same bankruptcy price, capped by the pool
   balance, the instrument maximum leverage and the immediate mark loss the vault would carry. The liquidation IOC crosses it and the vault holds the
   residual position. `perp-cli backstop --asset USDT` (or the `backstop:<asset>` read key) shows
   the vault account and positions.
4. Unfilled auction orders are remaining risk orders. The liquidator sweeps them after
   `--risk-order-ttl-ms` (default 60 s) through the `risk_orders` read and the existing
   `CancelPerpIntent` path; the backstop hold returns to the grouped pool when canceled.

The simple `StartLiquidation` command keeps the pre-auction behavior for compatibility and tests.
If the auction is not used, or the auction orders cannot fill (for example the bankruptcy price is
outside the allowed band), the existing waterfall still runs: insurance pool, ADL margin clawback
for users without an active engine ADL order, then the pro-rata socialized loss. The ordinary
dispatcher remains the sole engine writer for the liquidation IOC, ADL orders and the backstop;
the auction adds no new writer process.

The auction is consensus-affecting: perp wire is **v8** and the auction's snapshot semantics
landed in snapshot **v8**; the current snapshot is **v9** (preserving the v8 body and adding the
durable client-order-id mapping). Upgrade every perp voter together (or stop the group), together
with the dispatcher/ingestor/bridge/mark/funding/liquidator workers and the BFF client; v6/v7/v8
snapshots still load, but a mixed-version apply would produce different orders for the same
`StartLiquidationAuction` entry.

## Evidence

- `liquidation::tests` — partial sizing, full escalation, caps, decision ids.
- `funding::tests` — 8 h/1 h normalization, mark/index basis, cap, negative rate, boundary.
- `state::tests::liquidation_*` — decision idempotency/conflicts, stale mark/sequence, no-op on a
  healthy position, long/short exact settlement, partial fills and cancel re-arm, fees, funding
  between decision and fill, insurance surplus/deficit, ADL ordering, socialized loss and bad debt,
  reduce-only reservation caps, and funding repricing the risk index.
- `state::tests::{long_position_operations, short_position_operations, market_orders,
  fees_are_charged, mark_conditionals}` — limit/market/TIF/post-only shape handling and the full
  position lifecycle.
- `perp_pipeline::liquidation_pipeline_closes_at_the_bankruptcy_waterfall` — live ledger + engine +
  dispatcher + ingestor: open a 10x long, settle one funding epoch, drop the mark to 89, liquidate,
  fill at the resting bid, and verify the closed position, the maker, the ADL clawback and a
  non-close-only target.
- `state::tests::{engine_adl_auction_pairs_a_profitable_counterparty_at_bankruptcy,
  engine_adl_auction_pairs_a_profitable_long_for_a_short_liquidation}` — the auction creates a
  reduce-only counterparty at the bankruptcy price, the fills leave both users flat, and the
  insurance pool is untouched.
- `state::tests::{backstop_auction_funds_the_insurance_vault_and_returns_a_cancel,
  backstop_auction_fill_opens_the_vault_position}` — the pool funds the backstop hold, a cancel
  returns it, and a fill opens the `BACKSTOP_USER` position with the expected margin.
- `perp_pipeline::liquidation_auction_pairs_engine_adl_before_the_book` — live ledger + engine +
  dispatcher + ingestor: the ADL buy at the bankruptcy price wins over a better-priced competing
  bid, both positions close, and the target stays open.
- `cargo bench --bench positions` mass-crash drill:
  - `PERP_MASS_LONG=1` (100,000 liquidatable positions): 100,000 accepted auction decisions,
    no ADL counterparties (all positions are on the liquidated side), 4096-candidate scan
    ~0.79 ms, **drain ~254 ms**, decision p50 ~0.63 µs / p99 ~6.3 µs.
  - mixed 100,000 positions (50,000 longs liquidated against 50,000 profitable shorts): 50,000
    accepted liquidations + 50,000 engine ADL decisions, scan ~0.85 ms, **drain ~235-252 ms**,
    decision p50 ~1.3-1.5 µs / p99 ~11-18 µs.
  - The drill also fixed the decision-retention scan: a bounded rotation per push prevents an
    O(open-decisions) walk when every decision is pinned by a live auction order.
- **Latency SLO:** per-decision apply p99 **≤ 50 µs** and a 100k-position auction drain **≤ 2 s**
  on the development host. Run `PERP_SLO_CHECK=1 cargo bench --bench positions -- --check` (or
  `cargo bench --bench positions -- --check`) from `perp_ledger/` to enforce both. Override the
  limits with `PERP_SLO_DECISION_P99_US` and `PERP_SLO_DRAIN_MS`; use `PERP_MASS_POSITIONS` for a
  smaller drill. CI uses a looser 100 µs / 10 s regression ceiling because GitHub runners are
  slower than the development host. The numbers are single-host measurements and exclude the
  dispatcher/engine network time; the end-to-end pipeline test exercises that path separately. The
  first auction decision after a restart or a >1% checkpoint move warms the derived ADL index in
  O(positions); smaller mark ticks re-check live profitability without rebuilding. The drill warms
  it before timing and reports the steady-state auction path.
- The existing 10k-position drill remains available with `PERP_MASS_POSITIONS=10000`; the
  reduction-only reservation, band-sweep and reduce-only concurrency tests are unchanged.

- `state::tests::reduce_only_reservations_block_concurrent_over_close`,
  `reduce_only_fill_cannot_flip_the_position` and
  `mark_checkpoint_sweeps_out_of_band_risk_but_not_reduce_only_orders` cover the concurrency and
  band-sweep guards.
- `scripts/demo-perp-mvp.sh` starts `perp-mark`, `perp-funding` and `perp-liquidator`; `MVP_SMOKE=1`
  settles a funding epoch after opening positions and still flattens them.
- **OrbStack lab (2026-12-07, pre-auction):** the v9 perp ledger, v42 shared BFF, mark service, funding worker
  and liquidator are deployed in `match-eu-1`. Funding settled epochs 1–5 on the live cell (4
  positions, index 1.25 → 6.125; the 54000-mark epoch settled 3). A liquidation drill rested a
  0.11 BTC bid at 52000 from user 111, lowered the mock mark from 60000 to 54000, and observed:
  users 101 (0.1 BTC long) and 107 (0.01 BTC long) liquidated at 52000, the 0.2 BTC deficit
  clawed back from user 102's profitable short (margin 600.25 → 379.95), the insurance pool
  balanced at zero, and no further decisions after the mark returned to 60000. The BFF rejected a
  52000 bid at mark 60000 (`perp_price_band`, 1333 bps) and accepted the same bid at mark 54000,
  proving the pre-trade gate. `scripts/perp-mvp-k8s-smoke.sh` (users 111/112) passed with the
  v7 ledger and mark gate. The 2026-12-07 pass re-rolled the ledger and workers to v9 through the
  `PerpLedgerService` CR, verified the public mark payload's `openInterest`/`insuranceBalance`/
  `fundingEpoch`, and placed a BFF-generated stop conditional that the live mark worker triggered
  on the next tick (order 40, cancelled after verification). The trigger pass had been silently
  failing on a JSON-unsafe 128-bit conditional id; the JSON-safe `triggerable`/`decision` views
  fixed it.

## Explicitly deferred

These remain later policy slices (recorded under the #46 design gate and the #46f history):

- cross-margin/portfolio shortfall, socialized-loss governance and insurance-fund governance;
- dynamic premium-index/interest curves (the MVP uses the venue funding rate + instrument interest);
- user-range shard routing (deferred with #43e).

Per-cell read budgets are implemented (`perp_read_budget_*`, `--max-inflight-reads`,
`--max-inflight-read-units`, `--read-units-per-sec`, `PerpLedgerService.spec.readBudget`), alongside
the liquidator's per-instrument, per-cell decision and per-cell notional budgets. Engine-order ADL,
the bankruptcy-price backstop auction, the 100k drill and the latency SLO are implemented in the
previous sections.

## Running it

```sh
./scripts/demo-perp-mvp.sh

# separate terminals / scripts
perp-funding --ledger-addr 127.0.0.1:7200 --mark-addr 127.0.0.1:7300 \
  --instrument 1 --interval-ms 60000 --settle-on-start --rate 0.01

perp-liquidator --ledger-addr 127.0.0.1:7200 --mark-addr 127.0.0.1:7300 \
  --instrument 1 --target-health 1.25 --budget 16 \
  --cell-budget 64 --notional-budget 500000 \
  --risk-order-ttl-ms 60000 --risk-sweep-ms 5000

perp-cli --perp-addr 127.0.0.1:7200 funding --instrument 1
perp-cli --perp-addr 127.0.0.1:7200 funding-settle --instrument 1 \
  --epoch 1001 --index 7.25
perp-cli --perp-addr 127.0.0.1:7200 liquidations --instrument 1 --mark 58900
perp-cli --perp-addr 127.0.0.1:7200 liquidate --decision-id 1 --user 7 \
  --instrument 1 --position-seq 1 --volume 1 --mark-epoch 2 --mark 58900 --auction
perp-cli --perp-addr 127.0.0.1:7200 risk-orders --instrument 1 --limit 256
perp-cli --perp-addr 127.0.0.1:7200 backstop --asset USDT
perp-cli --perp-addr 127.0.0.1:7200 insurance --pool 1
perp-cli --perp-addr 127.0.0.1:7200 fund-insurance \
  --transfer-id 1 --pool 1 --asset USDT --amount 1000
```

Kubernetes: `k8s_control_plane/deploy/perp-btcusdt.yaml` adds `perp-btcusdt-funding` and
`perp-btcusdt-liquidator` Deployments, the mark service, and the NetworkPolicy that admits the risk
workers to the mark and ledger APIs.
