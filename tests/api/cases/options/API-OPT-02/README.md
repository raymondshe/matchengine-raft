# API-OPT-02 — Limit order lifecycle and TIF

Funds the fixed and an isolation account, resets collateral, and checks a GTC
resting buy's exact premium+worst-fee hold, amend price/volume hold delta, an
off-tick amend rejection with terms/account unchanged, and cancel release.

A maker GTC buy and crossing IOC sell fill at a controlled interior tick with
exact linear premium, maker-zero/taker `0.0003` fees, position entry/margin and
account cash accounting, then close via reduce-only GTC sell / IOC buy at a
second tick. A two-contract GTC buy partially fills against one IOC sell, the
remainder is canceled, and both positions close flat. Also checks IOC no-fill
cancellation, FOK unfillable terminal preflight, GTX/post-only resting and
crossing rejection with no fill, and reduce-only-flat rejection. Collateral is
withdrawn at the end.
