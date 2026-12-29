# API-X-04 — Large/parallel request behavior

Uses independent raw HTTP clients on parallel threads with barriers:

- 8 simultaneous native spot placements with the same `client_order_id` and
  payload converge on one intent, one open order, one allOrders row and one
  hold; cancel restores exact baseline assets;
- a simultaneous cancel and amend on the same resting order has an accepted
  winner, converges to one deterministic readable state (`CANCELED` or `NEW` at
  the amended price), never leaves duplicate open orders, remains identical on
  repeated reads and restores baseline assets after cleanup;
- 4 concurrent duplicate batch placements produce exactly one open/history row
  per client id and restore balances after batch cleanup;
- an 8-thread × 25-request near-limit weight burst on `/api/v3/exchangeInfo`
  with a unique `X-MBX-APIKEY` stays under the limit with HTTP 200,
  monotonic non-zero used-weight headers and a higher follow-up weight, without
  mutating balances.
