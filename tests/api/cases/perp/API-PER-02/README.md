# API-PER-02 — Position lifecycle

Normalizes any pre-existing shared-user perp position to flat with a reduce-only
market order, then executes open long, add long, partial reduce, full close,
open short, same-direction and over-close reduce-only rejections, a
non-reduce-only flip to long, and final close. Every transition is checked
against an independent exact-decimal oracle for size, entry, margin, realized
PnL, fees, available/held collateral, `/api/v1/perp/positions` and
`/fapi/v1/positionRisk`; the case ends flat.
