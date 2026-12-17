# Exchange/venue findings from liquidity-rs maker/simulator log review

Date: 2026-12-17 (UTC)
Scope: quickstart cluster `matchengine-raft` components observed through the
liquidity-rs spot/perp/options makers and trade simulator logs.
Local liquidity-rs findings are tracked separately in
`/Users/raymond/src/liquidity-rs/reports/2026-12-17-mm-trade-sim-log-review.md`.

## 1. Perp collateral hold leak in BFF `amended_hold`

Observed: user-1 perp `locked` rose from ~870 USDT at 04:15 UTC to ~100,091
USDT at 08:05 UTC while net position stayed <0.05 BTC and open orders stayed
small; free collateral collapsed to ~2.5 USDT, producing 16,925+
`insufficient perp collateral` rejections. At 09:29:36 UTC the venue account
jumped to locked 23,598.44 / total 100,124.27 without local order events, and
the ~10:56 perp-ledger rollout restored normal locking (~864–900 USDT).

Root cause: `order_system/src/perp_flow.rs::amended_hold` computes

```
scale = intent.hold_amount / initial_margin(intent.price * intent.open_volume())
new_hold = initial_margin(new_price * new_open_volume) * scale
```

`order_intent.hold_amount` is not reduced after partial fills (only
`holds[hold_id].remaining` is consumed by `take_margin`), so for a partially
filled order `current_required` is based on the smaller remaining open volume
while the numerator stays the full original hold. The ratio inflates by
`original_open / remaining_open`, and subsequent quantity/price amends
multiply the reserved hold. Under the amend storm (depth-size jitter + 1s
requotes) this repeatedly duplicates collateral until exhausted.

Fix direction: preserve the original reserve/fee ratio using total order terms
(`price * volume`) or derive the delta from remaining hold, not from the
un-reduced full `hold_amount` over remaining open volume. Add a regression test
for partial fill → quantity/price amend hold accounting.

Related: recent commit `bd0bc5f` fixed late-fill amended terms / target
close-only latch; the amend hold formula remains separate.

## 2. Options ledger cancel outbox stuck forever on expired contract

Observed: order `717000085205675537` (contract `685209127`,
`QQQ-261216-680-P`) remains `state=Open`, `cancel_pending=true`, `cancel=Pending`
for hours after the contract expired/rotated. `GET
/options/v1/orders/717000085205675537` returns the open view with old
`pending_amend` data (`new_price=39.5`). The liquidity-rs maker cannot clear
its closing tracker because the ledger never reports the order terminal and
`cancel_pending` already suppresses further cancel calls.

Fix direction: when an options contract settles/expires or its target/engine is
gone, fail or finalize pending cancel/amend outboxes (`Dead`/terminal) instead
of leaving `Pending` forever. Order views should also expose symbol/expiry (or
support cancel by order id without requiring a target symbol) so clients do not
have to guess symbols for stale contracts.

## 3. Options pricer/index-feed stale snapshots trigger `stale_risk`

Observed: `quick-options-pricer` logs repeatedly:

```
WARN options_pricer: snapshot refresh failed; serving last-good cache degraded error=underlying sources: stale_underlying
```

While the risk checkpoint is stale, the options ledger rejects Sell quotes
with `options rejected: stale_risk` (thousands per 5 minutes). This is not a
liquidity-rs bug; local maker retry/backoff/log throttling was added, but the
feed freshness itself needs venue-side attention (index feed stale handling or
appropriate risk-age policy/alerting).

## 4. Cluster rollout effects observed during review

- `target_closed` burst around 07–09 UTC and repeated after 09:29 UTC;
  perp mark-halt responses (`mark is older than ...`, `mark is unhealthy`);
  BFF 502s and options collateral `Connection refused` bursts during
  09:25–11:15 UTC rollouts; perp-ledger restart ~10:56 UTC; options pricer pod
  restarts/degraded cache.
- These align with cluster rollout/restart windows, not local order-state
  corruption. `invalid_order` (1,009) is mostly Dec 15 09 UTC legacy noise.
