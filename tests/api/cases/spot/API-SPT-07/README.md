# API-SPT-07 — Cancel/amend/batch/cancelReplace

Exercises native batch placement and batch cancel with exact hold release,
all-or-nothing invalid batch and empty/oversized cancel validation, native
amend with exact ratio-preserving hold delta plus failed/terminal amend
rejection, symbol-scoped `/api/v3/openOrders` mass cancel (and missing-symbol
error), and `/api/v3/order/cancelReplace` `STOP_ON_FAILURE`/`ALLOW_FAILURE`
success, unknown-old, invalid-replacement and invalid-mode paths.
