# API-DLV-05 — Close-only and expiry halt

Enters delivery `close_only` through the fixture-only ledger CLI (restoring
`trading` in a finally-style wrapper): new non-reduce limit and conditional
orders reject with `delivery_contract_not_trading`, a reduce-only resting sell
is accepted with an exact fee-only reserve and cancel release, and a
pre-existing resting order can be canceled. After restoring `trading` a new
non-reduce order is accepted and canceled.

Enters `expiry_halt`, verifies new risk and even reduce-only placements reject,
runs one fixture `delivery-expiry --once` tick to cancel the pre-existing
working order, checks the order reaches CANCELED/EXPIRED and its hold releases,
then restores `trading`, closes the long flat and withdraws all collateral.
Status visibility is asserted through `/delivery/v1/contracts`
(`close_only`/`CLOSE_ONLY`, `expiry_halt`/`HALTED`). Time-driven cutoff and
wall-clock expiry remain pinned in the manifest gap
`delivery-time-driven-expiry-clock-fixture-required`.
