# API-SPT-05 — Stop orders

Parks native stop-limit and stop-market orders, confirms their book/stop
projection and hold, cancels before trigger with exact hold release, and parks
a `/api/v3` `STOP_LOSS_LIMIT`. A controlled self-trade sequence moves the last
trade to the stop trigger and fills the child stop-limit against a resting
maker with exact balance accounting. `TAKE_PROFIT*` is rejected as documented;
`/api/v3 STOP_LOSS` is pinned to its current `400 -2010` rejection (manifest gap
`spot-v3-stop-loss-rejected`).
