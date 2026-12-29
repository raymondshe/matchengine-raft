# API-OPT-08 — Batch, mass cancel and listen-key REST lifecycle

Funds main and second accounts and exercises native options batching:
mixed valid+invalid batch preserves result order and item-local error while the
valid order rests; duplicate client IDs and empty batches reject without
mutation; a mixed call/put batch reports empty top-level target and per-item
targets; explicit cancel batch cancels a valid order and reports an unknown id
item-local error in request order, with duplicate-id/empty validation.

Scoped mass cancel checks symbol filter (only main user's call order), then
underlying filter (main put order) while the second user's call order survives,
then cancels the second user's order by symbol; main/other accounts reconcile
exactly to their pre-order balances. Unsigned `/eapi/v1/{batchOrders,
allOpenOrders,listenKey}` reject `401 bad_api_key`. Native
`/options/v1/private/listen-key` creates a key, keepalive returns the same key,
delete returns `{}`, a subsequent keepalive rotates to a different key, and
malformed userId requests return `400`.
