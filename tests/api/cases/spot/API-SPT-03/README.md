# API-SPT-03 — Market orders

Sweeps base-volume Spot market buy and sell orders, checks taker commissions
and exact received-asset accounting from `myTrades`, and verifies no remainder
rests. Both native `volume_unit=quote` and compatibility `quoteOrderQty` are
pinned to the current `400 -1100` ledger base-volume rejection (manifest gap
`spot-quote-volume-rejected-in-ledger-mode`) with no balance or order mutation.
Partial book exhaustion is covered by FOK/IOC limit cases without draining the
shared book; a controlled empty-book fixture is a Phase 3 item.
