# API-SPT-11 — Spot reconciliation and conservation

Checks exact per-asset `free`/`locked` conservation against `/api/v1/freeze`
estimates for a resting buy and sell, validates `/api/v3/account` agrees with
`/api/v1/assets`, fills part of the buy and verifies total-outside-holds
conservation from `myTrades`, cancels both orders and asserts balances equal
baseline plus fills. A Spot↔perp deposit/withdraw round-trip restores balances
exactly; every accepted step keeps all free/locked values non-negative.
