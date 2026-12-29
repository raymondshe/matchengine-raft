# API-OPT-07 — Close-only, reduce-only and lifecycle gates

Opens a controlled long/short pair plus a resting non-reduce buy, then enters
options `close_only` via the fixture-only options-ledger CLI inside a
restore-to-trading wrapper (polling `/options/v1/contract` and `/chain`
`tradingStatus=CLOSE_ONLY`). Under close-only a new non-reduce placement rejects
`400 -2010 options_contract_not_trading` before any hold, the resting order
cancels successfully with exact account release, and a reduce-only sell posts
only its exact fee reserve before crossing a reduce-only buy to close both
positions flat with exact cash/PnL accounting.

After restoring trading a new non-reduce order is accepted and canceled with
account restoration. Retained historical settled contract metadata remains
queryable. Clock-driven stale last-trade cutoff/auto-expiry is pinned as
`options-stale-last-trade-cutoff-fixture-required`.
