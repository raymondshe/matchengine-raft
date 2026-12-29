# API-X-02 — Read-after-restart continuity

Uses a fixture-only rolling restart of the two-replica stateless `quick-orders`
deployment (deletes one ready replica via `kubectl`, waits for two ready
replacements and public `/ready`) to verify public REST continuity across a BFF
process restart:

- spot partial-fill maker order: compat order read, `/openOrders`, native
  `status_url` state/sequence, exact asset balances, same-key replay returns the
  same intent and one history row;
- perp resting order: compat read, `/openOrders`, `status_url`, account state,
  same-key replay without duplicate intent/history;
- options long position plus resting GTC order: exact account/position oracle
  and order read-back before/after;
- completed options collateral transfer row equality and same-key replay
  without duplicate transfer; historical delivery settlement response equality.

Restarting single dispatcher/ledger/mark/settlement workers mid-pending or
mid-settlement on a disposable stack is pinned as
`restart-worker-ledger-continuity-fixture-required`; the shared quickstart lab
has no safe drain/restart hook for those cells.
