# API-SPT-01 — Limit GTC maker/taker lifecycle

Rests a Spot GTC maker at the interior midpoint, checks the public book/open-order
views and exact hold, amends price and volume (new engine sequence and adjusted
hold), fills 0.01 against a self-crossing taker, cancels the remainder, and
verifies exact balance deltas and maker/taker fees from `myTrades`. A second
cycle rests two makers at one price and proves FIFO by filling them in order.
