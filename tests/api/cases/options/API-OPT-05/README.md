# API-OPT-05 — Position lifecycle and account views

Funds the fixed and second options accounts and drives controlled two-account
crossing fills: long open 1, add 1 (linear average entry), reduce-only partial
close 1 (realized PnL and released short margin), full close, then symmetric
short open/add/partial reduce/full close. Every step checks an independent
linear-options Decimal oracle for available/held, signed position size, average
entry, margin, realized PnL, exact premium and taker fees, and asserts native
`/options/v1/account`, `/positions`, `/overview`, `/state` and `/margin`
agreement. Unsigned `/eapi/v1/{position,marginAccount,userTrades}` all return
`401 bad_api_key` while the quickstart lacks an options API key.

Finally opens one call and one put long on the same QQQ underlying, checks
`/positions?underlying=QQQ` aggregates both contracts while symbol-scoped
positions/overview/state return only the selected contract and underlying
account cash matches exact premiums, then closes both flat and withdraws all
collateral.
