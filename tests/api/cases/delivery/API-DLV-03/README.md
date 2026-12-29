# API-DLV-03 — Conditional orders

Checks delivery mark-trigger conditional placement/list/get/duplicate/conflict
for a pending limit conditional with exact base-coin margin + worst-case fee
hold, cancel release, price-band/trigger-kind/zero-trigger/step/leverage, and
reduce-only-flat rejections with no mutation. Opens a two-contract long, places
coexisting pending reduce-only TP (limit) and SL (market) conditionals with
exact fee-only reserves, lists and cancels them, and closes flat.

Two contract gaps are pinned in `tests/api/manifests/routes.json`:
`delivery-conditional-trigger-worker-missing` (a crossed delivery conditional
remains pending because no delivery worker sweeps triggerable conditionals) and
`delivery-mark-health-outage-fixture-required` (stale/unhealthy mark injection
is unavailable; live healthy mark and price-band gates are asserted).
