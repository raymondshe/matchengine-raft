# API-X-03 — Fee, PnL and conservation invariants

Exercises accepted events end-to-end with exact Decimal accounting:

- spot market buy then sell with nonzero taker fees: every `myTrades` commission
  matches the rate formula and balance deltas match the independent spot oracle;
- perp USDT spot→perp transfer, market open, fixture funding epoch (`perp-cli
  funding-settle`) and reduce-only close: per-fill commission, funding accrual
  paid from margin, realized PnL, total account identity, withdrawal back to
  spot and transfer history rows all reconcile in exact Decimal values;
- controlled two-account delivery inverse open/close pair at interior prices:
  per-user oracle matches at every fill, delivery BTC account balances agree,
  total fees reconcile the sum of both accounts, withdrawals restore spot BTC;
- controlled two-account options premium open/close pair: per-user long/short
  account oracles match through flat close, total fees reconcile the combined
  cash, and withdrawals restore spot USD.

Every observed account keeps non-negative available/held balances.
