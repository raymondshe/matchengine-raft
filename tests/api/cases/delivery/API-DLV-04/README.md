# API-DLV-04 — Position lifecycle

Uses two collateralized delivery accounts crossing controlled interior-tick
orders to exercise open long 2, add long 3 with harmonic entry, reduce-only
partial close 2, reduce-only over-close and wrong-direction rejections with no
mutation, a non-reduce-only flip from long 3 to short 1, and reduce-only close
to flat. After every fill an independent inverse Decimal oracle checks exact
base-coin available/held, entry, margin, realized PnL, liquidation price, risk
projections and delivery-position/account views for both participants.

Finishes with delivery order-history user/symbol filters, limit clamping,
newest-first rows and `before` cursor exclusion using the captured account
sequence; the missing created-seq cursor field is pinned as a manifest gap.
