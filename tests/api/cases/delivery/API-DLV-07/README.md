# API-DLV-07 — Spot-delivery bridge and cancellation

Deposits BTC from spot to delivery and retries the same `client_transfer_id`
to prove one `transfer_id`, one history row, and a single spot debit/collateral
credit. A 999-BTC delivery withdrawal is accepted durably then fails with an
insufficient reason without changing spot or delivery balances.

Places a resting delivery Buy order, checks exact base-coin margin + worst-fee
hold, shared account free/locked agreement with `/delivery/v1/account`,
`/delivery/v1/orders` vs `/fapi/v1/openOrders`, amends price/volume with exact
hold delta, rejects an off-tick amend without changing terms/account, cancels
with hold release, rejects a terminal amend with `409 -1000 order_terminal`,
checks flat position read agreement, and withdraws all collateral back to the
exact pre-test spot balance. Bridge-down failure injection is pinned as the
manifest gap `delivery-bridge-down-fixture-required`.
