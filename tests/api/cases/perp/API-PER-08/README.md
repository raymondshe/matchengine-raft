# API-PER-08 — Cancel/amend/mass/batch and isolation

Exercises perp amend hold deltas with an exact oracle, rejects an off-tick amend
without changing account or order terms, cancels by order ID and client order
ID, places and cancels a two-order native batch (plus atomic rejection of a
batch with one invalid item and empty cancel-batch validation), and checks
`DELETE /fapi/v1/allOpenOrders` symbol, side and user scoping across
`BTCUSDT-PERP` and `ETHUSDT-PERP`.

Cross-user isolation uses a second account that is spot-seeded only when the
suite runs in fixed-user mode, then bridged to perp through the public transfer
REST API. The second user's resting BTC order must survive the main user's
symbol/side/user cancel-all calls and the transfer is withdrawn at the end.
