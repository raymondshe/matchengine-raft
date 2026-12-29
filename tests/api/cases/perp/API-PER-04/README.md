# API-PER-04 — Mark-trigger TP/SL conditionals

Normalizes the user to flat, opens a controlled 0.0006 long, then checks a
non-reduce conditional's placement/list/get/duplicate/conflict/cancel and exact
hold release, price-band and trigger validation rejects, and coexistence of
pending reduce-only TP and SL conditionals. A take-profit trigger already
crossed by the live mark is left to the mark worker; once triggered it spawns a
resting reduce-only child order, which reserves reduce-only volume so a sibling
over-close reduces with `invalid_order` while a fitting sibling rests. The case
cancels children, closes the position and leaves no pending conditionals.
Stale/unhealthy mark outage injection is pinned as a fixture gap in the
manifest.
