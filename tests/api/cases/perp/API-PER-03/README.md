# API-PER-03 — Margin, leverage and fees

Flattens any shared-user perp position, checks zero/above-cap/non-integer
leverage rejection with no mutation, then compares exact freeze-preview hold
amounts at leverage 1 versus max leverage (including fee reserve) with account
available/held deltas on rest/cancel. Opens and closes a small position with
0.001 taker fees, verifies exact commission and realized PnL through the
independent oracle and the `userTrades`/`income` `COMMISSION` and
`REALIZED_PNL` rows, then checks Spot↔perp deposit retry idempotency, a normal
withdrawal, and an insufficient-collateral withdrawal that fails without state
change.
