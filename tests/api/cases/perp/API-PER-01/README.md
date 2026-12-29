# API-PER-01 — Limit and market lifecycle

Rests a perp maker at the interior midpoint, verifies the exact freeze/account
hold delta, amends price/volume with the ratio-preserving hold formula, rejects
a bad-tick amend without mutation and cancels back to baseline. Covers post-only
rest/cross rejection, an IOC partial fill at best ask that cancels its
remainder, a reduce-only market close back to baseline size, an unfillable FOK
rejection and stable pre-hold rejections for quote-volume, iceberg and stop
fields.
