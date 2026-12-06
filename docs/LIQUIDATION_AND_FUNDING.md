# Funding and liquidation MVP (#46f)

This is the full workflow MVP for perpetual funding and mark-price liquidation. It verifies the
architecture end to end:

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

A liquidation fill is settled at the **bankruptcy price**, not the actual fill price:

```text
settlement_pnl = pnl(bankruptcy)
actual_pnl     = pnl(fill)
delta          = actual_pnl - settlement_pnl - liquidation_fee
```

- `delta > 0`: the pool keeps the surplus (clearing pays the pool).
- `delta < 0`: the deficit is absorbed in order by the grouped insurance pool, profitable positions
  ranked by leveraged PnL (ADL margin clawback), and a pro-rata socialized loss across open margins.
  Every debit credits the clearing account; the unallocated remainder is bad debt recorded in the
  decision evidence.

The user is left whole at bankruptcy (their released margin offsets the settlement loss, modulo
accrued funding). A better-than-bankruptcy fill does not overpay the user; the surplus goes to the
pool. The pool can be seeded with `FundInsurance` (reserved transfer namespace) and accrues
liquidation fees.

## Evidence

- `liquidation::tests` — partial sizing, full escalation, caps, decision ids.
- `funding::tests` — 8 h/1 h normalization, mark/index basis, cap, negative rate, boundary.
- `state::tests::liquidation_*` — decision idempotency/conflicts, stale mark/sequence, no-op on a
  healthy position, bankruptcy settlement, insurance surplus/deficit, ADL depletion, funding
  shortfall.
- `perp_pipeline::liquidation_pipeline_closes_at_the_bankruptcy_waterfall` — live ledger + engine +
  dispatcher + ingestor: open a 10x long, settle one funding epoch, drop the mark to 89, liquidate,
  fill at the resting bid, and verify the closed position, the maker, the ADL clawback and a
  non-close-only target.
- `cargo bench --bench positions` mass-crash drill: on 10,000 positions, `liquidation_candidates`
  at a 40 mark took ~0.42 ms to return 4,096 candidates; 4,096 accepted `StartLiquidation`
  decisions measured p50 ~0.33 µs / p99 ~0.71 µs (max ~0.36 ms) with the O(1) active-liquidation
  index. The same run measured a 10,000-position funding chunk at ~3.0 ms and fill apply at
  p50 0.75 µs / p99 0.96 µs.
- `state::tests::reduce_only_reservations_block_concurrent_over_close`,
  `reduce_only_fill_cannot_flip_the_position` and
  `mark_checkpoint_sweeps_out_of_band_risk_but_not_reduce_only_orders` cover the concurrency and
  band-sweep guards.
- `scripts/demo-perp-mvp.sh` starts `perp-mark`, `perp-funding` and `perp-liquidator`; `MVP_SMOKE=1`
  settles a funding epoch after opening positions and still flattens them.
- **OrbStack lab (2026-12-07):** the v9 perp ledger, v42 shared BFF, mark service, funding worker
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

These are recorded in `TODO.md` #46f rather than implemented in the MVP:

- engine-order ADL (the MVP ADL is a margin clawback), auctioned liquidation and a backstop vault;
- cross-margin/portfolio shortfall, socialized-loss governance and insurance-fund governance;
- the 100k mass-liquidation drill and a published liquidation latency SLO (the 10k drill is in the
  positions bench);
- dynamic premium-index/interest curves (the MVP uses the venue funding rate + instrument interest);
- a leader-aware multi-voter perp client and per-cell liquidation budgets beyond the worker budget.

## Running it

```sh
./scripts/demo-perp-mvp.sh

# separate terminals / scripts
perp-funding --ledger-addr 127.0.0.1:7200 --mark-addr 127.0.0.1:7300 \
  --instrument 1 --interval-ms 60000 --settle-on-start --rate 0.01

perp-liquidator --ledger-addr 127.0.0.1:7200 --mark-addr 127.0.0.1:7300 \
  --instrument 1 --target-health 1.25 --budget 16

perp-cli --perp-addr 127.0.0.1:7200 funding --instrument 1
perp-cli --perp-addr 127.0.0.1:7200 funding-settle --instrument 1 \
  --epoch 1001 --index 7.25
perp-cli --perp-addr 127.0.0.1:7200 liquidations --instrument 1 --mark 58900
perp-cli --perp-addr 127.0.0.1:7200 insurance --pool 1
perp-cli --perp-addr 127.0.0.1:7200 fund-insurance \
  --transfer-id 1 --pool 1 --asset USDT --amount 1000
```

Kubernetes: `k8s_control_plane/deploy/perp-btcusdt.yaml` adds `perp-btcusdt-funding` and
`perp-btcusdt-liquidator` Deployments, the mark service, and the NetworkPolicy that admits the risk
workers to the mark and ledger APIs.
