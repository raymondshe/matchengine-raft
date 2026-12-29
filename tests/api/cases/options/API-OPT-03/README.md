# API-OPT-03 — Market extension and margin extensions

Checks native SELL quote leverage scaling and exact premium/fee/required-hold
formulas, leverage caps for standard and market-maker modes (capped by the
contract's `maxLeverage=5`), invalid marginMode rejection, `max_initial_margin`
quote-exceeded gating, stale/future `expected_risk_epoch` rejection within the
same error path, paid-in-full BUY ignoring old expected epochs, and insufficient
collateral on a zero-balance account.

Funds both accounts and opens a market-maker short against a long taker to
verify order `requested_leverage`/`margin_mode`/`risk_epoch`, position margin,
exact linear cash flow, and `/options/v1/margin` liability/health read-back,
then closes both flat. Unsigned `/eapi/v1/order` MARKET rejects `401`; the
MARKET extension's eapi-only exposure and pricer stale-checkpoint clock fixture
are pinned in the manifest gaps `options-market-extension-eapi-only` and
`options-pricer-stale-checkpoint-fixture-required`.
