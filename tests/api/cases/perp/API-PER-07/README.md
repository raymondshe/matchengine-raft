# API-PER-07 — Liquidation and ADL/insurance

Flattens the shared user, opens a 0.0004 long at 20× leverage and drives a
partial (0.0002) then full (0.0002) mark-price liquidation through the
fixture-only `perp-cli liquidate` admin hook with a far-below-liquidation-price
mark and fresh epoch. Public reads assert exact released-margin, realized PnL,
held/available, `positionRisk` and account projection transitions, positive
insurance surplus bounded by released margin, idempotent duplicate decisions,
and absence of a `forceOrders` route. Liquidation orders appear in `allOrders`
with generated `seq-<id>` clientOrderIds, while their `userTrades` fills carry
an empty `clientOrderId` and are linked only by `orderId`; ADL auction/backstop
pairing and stale mark fixture gaps are pinned in the manifest.
