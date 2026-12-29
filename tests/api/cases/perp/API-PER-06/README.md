# API-PER-06 — Funding lifecycle

Checks `/fapi/v1/premiumIndex`, `/fapi/v1/fundingRate` and
`/fapi/v1/openInterest` shape/agreement, opens a controlled 0.0005 long and
uses the fixture-only `perp-cli funding-settle` hook (with `--chunk 1`) to drive
a positive funding epoch (long pays from margin; exact margin/held/funding_index
deltas) and a negative epoch (long receives; exact restoration), asserting the
account risk funding epoch/index advances and a duplicate epoch is rejected
without double settlement. Funding is currently absent from `/fapi/v1/income`
and insurance-shortfall/socialized paths need under-margined fixtures; both are
pinned in the manifest known gaps.
