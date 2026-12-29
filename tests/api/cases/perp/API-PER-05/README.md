# API-PER-05 — Mark, price-band and risk gates

Reads the live mark/index health and sources, rejects new risk-increasing limit
orders just outside both sides of the 500 bps band with `400 -1013
perp_price_band` and no account/order mutation, opens a small long and checks
`account_risk` plus `positionRisk` projections, and proves a reduce-only limit
order far outside the band still rests (de-risking bypass) before cancelling and
flattening. Controlled mark-band sweeps and stale/unhealthy mark outage
recovery require a mark fixture hook and are pinned in the manifest gap
`perp-mark-health-outage-fixture-required`.
