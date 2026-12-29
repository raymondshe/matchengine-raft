# API-OPT-06 — Expiry, exercise and cash settlement

Pins the controlled-expiry fixture boundary and checks the observable pieces:
the active contract's native settlement record is null (no early exercise),
`/eapi/v1/exerciseHistory` is a JSON array, retained `/options/v1/contracts`
metadata includes historical `settled` contracts with `autoExercise`,
`expiryTs` and `settlementTs`, while retired contracts are no longer in the BFF
active target catalog (native settlement → `404 unknown_target`, eapi mark →
`400 invalid_symbol`). Unsigned `/eapi/v1/{exerciseRecord,bill}` return
`401 bad_api_key`.

Automatic European exercise for ITM/ATM/OTM long/short, intrinsic payoff,
settlement/exercise fees, insurance/shortfall, exercise records, bill and
single-pay retry require expiring a disposable chain or a controlled clock; the
quickstart's shared 2027 active chain is not destructively expired. This is
pinned in `options-expiry-exercise-settlement-fixture-required` and
`options-retired-contract-settlement-not-addressable`.
